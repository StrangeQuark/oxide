use anyhow::{Context, Result, bail};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsString,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

pub(crate) mod stored_path;

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSpec {
    pub id: String,
    pub name: String,
    pub executable: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub env_from: BTreeMap<String, String>,
    pub cwd: Option<PathBuf>,
    pub documentation: Option<String>,
}

pub fn baseline_env() -> impl Iterator<Item = (&'static str, OsString)> {
    // Keep the user's runtime and credential store locations. Provider environment
    // credentials are forwarded individually by the selected profile.
    [
        "PATH",
        "HOME",
        "USERPROFILE",
        "USER",
        "LOGNAME",
        "SHELL",
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "TMPDIR",
        "TMP",
        "TEMP",
        "SystemRoot",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_CACHE_HOME",
        "XDG_RUNTIME_DIR",
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XAUTHORITY",
        "DBUS_SESSION_BUS_ADDRESS",
        "SSH_AUTH_SOCK",
    ]
    .into_iter()
    .filter_map(|key| env::var_os(key).map(|value| (key, value)))
}

impl AgentSpec {
    pub fn environment(&self) -> BTreeMap<OsString, OsString> {
        let mut result: BTreeMap<_, _> = baseline_env()
            .map(|(key, value)| (key.into(), value))
            .collect();
        result.extend(
            self.env
                .iter()
                .map(|(key, value)| (key.into(), value.into())),
        );
        result.extend(
            self.env_from
                .iter()
                .filter_map(|(key, source)| env::var_os(source).map(|value| (key.into(), value))),
        );
        result
    }

    pub fn executable_path(&self, root: &Path) -> Result<PathBuf> {
        if self.executable.components().count() > 1 || self.executable.is_absolute() {
            return root
                .join(&self.executable)
                .canonicalize()
                .with_context(|| format!("Could not locate {}", self.executable.display()));
        }
        let search = env::var_os("PATH").unwrap_or_default();
        env::split_paths(&search)
            .filter(|dir| dir.is_absolute())
            .map(|dir| dir.join(&self.executable))
            .find(|path| path.is_file())
            .with_context(|| format!("{} is missing from PATH", self.executable.display()))
    }
}

fn builtin_agents() -> Vec<AgentSpec> {
    [
        (
            "codex",
            "Codex",
            "codex-acp",
            &[][..],
            &["CODEX_API_KEY", "OPENAI_API_KEY", "CODEX_HOME"][..],
            "https://github.com/agentclientprotocol/codex-acp",
        ),
        (
            "claude",
            "Claude Code",
            "claude-agent-acp",
            &[],
            &["ANTHROPIC_API_KEY", "CLAUDE_CONFIG_DIR"],
            "https://github.com/agentclientprotocol/claude-agent-acp",
        ),
        (
            "gemini",
            "Gemini CLI",
            "gemini",
            &["--acp"],
            &[
                "GEMINI_API_KEY",
                "GOOGLE_API_KEY",
                "GOOGLE_APPLICATION_CREDENTIALS",
                "GOOGLE_CLOUD_PROJECT",
                "GOOGLE_CLOUD_LOCATION",
            ],
            "https://geminicli.com/docs/get-started/authentication/",
        ),
        (
            "grok",
            "Grok Build",
            "grok",
            &["agent", "stdio"],
            &["XAI_API_KEY", "GROK_HOME"],
            "https://github.com/xai-org/grok-build",
        ),
        (
            "opencode",
            "OpenCode",
            "opencode",
            &["acp"],
            &[],
            "https://opencode.ai/docs/cli/acp/",
        ),
    ]
    .into_iter()
    .map(|(id, name, executable, args, keys, doc)| AgentSpec {
        id: id.into(),
        name: name.into(),
        executable: executable.into(),
        args: args.iter().map(|arg| (*arg).to_owned()).collect(),
        env: BTreeMap::new(),
        env_from: keys
            .iter()
            .map(|key| ((*key).into(), (*key).into()))
            .collect(),
        cwd: None,
        documentation: Some(doc.into()),
    })
    .collect()
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub shell: Option<PathBuf>,
    pub idle_agent_minutes: u64,
    pub agents: Vec<AgentSpec>,
    #[serde(skip)]
    pub overrides: BTreeSet<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            shell: None,
            idle_agent_minutes: 15,
            agents: Vec::new(),
            overrides: BTreeSet::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let mut config: Self = if path.exists() {
            toml::from_str(&read_limited(path, 256 * 1024)?).map_err(|error: toml::de::Error| {
                anyhow::anyhow!("Invalid TOML in {} · {}", path.display(), error.message())
            })?
        } else {
            Self::default()
        };
        let mut agents = builtin_agents();
        for spec in config.agents.drain(..) {
            if spec.id.is_empty() || spec.name.is_empty() || spec.executable.as_os_str().is_empty()
            {
                bail!("Agent id, name and executable must be nonempty");
            }
            for key in spec.env.keys() {
                let name = key.to_ascii_uppercase();
                if ["API_KEY", "TOKEN", "PASSWORD", "SECRET", "PRIVATE_KEY"]
                    .iter()
                    .any(|candidate| name == *candidate || name.ends_with(&format!("_{candidate}")))
                {
                    bail!(
                        "Use env_from for sensitive variable {key} in agent {}",
                        spec.id
                    );
                }
            }
            config.overrides.insert(spec.id.clone());
            if let Some(index) = agents.iter().position(|agent| agent.id == spec.id) {
                agents[index] = spec;
            } else {
                agents.push(spec);
            }
        }
        config.agents = agents;
        Ok(config)
    }

    pub fn shell(&self) -> PathBuf {
        self.shell
            .clone()
            .or_else(|| env::var_os("SHELL").map(PathBuf::from))
            .unwrap_or_else(|| {
                if cfg!(windows) {
                    "cmd.exe".into()
                } else {
                    "/bin/bash".into()
                }
            })
    }
}

pub struct Locations {
    pub config: PathBuf,
    pub state: PathBuf,
}

impl Locations {
    pub fn discover() -> Result<Self> {
        if let Some(path) = env::var_os("OXIDE_STATE_DIR") {
            let path = PathBuf::from(path);
            return Ok(Self {
                config: path.join("config.toml"),
                state: path,
            });
        }
        let dirs = ProjectDirs::from("dev", "Oxide", "Oxide")
            .context("Could not locate the user configuration directory")?;
        Ok(Self {
            config: dirs.config_dir().join("config.toml"),
            state: dirs.data_local_dir().to_owned(),
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub dark: bool,
    pub explorer: bool,
    pub assistant: bool,
    pub terminal: bool,
    pub terminal_on_startup: bool,
    pub check_for_app_updates: bool,
    pub explorer_width: f32,
    pub assistant_width: f32,
    pub terminal_height: f32,
    #[serde(with = "stored_path::list")]
    pub recent: Vec<PathBuf>,
    #[serde(with = "stored_path::list")]
    pub trusted: Vec<PathBuf>,
    #[serde(with = "stored_path::map")]
    pub workspaces: BTreeMap<PathBuf, WorkspaceState>,
}

#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceState {
    #[serde(with = "stored_path::list")]
    pub files: Vec<PathBuf>,
    #[serde(with = "stored_path::optional")]
    pub active: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            dark: true,
            explorer: true,
            assistant: true,
            terminal: false,
            terminal_on_startup: true,
            check_for_app_updates: true,
            explorer_width: 238.0,
            assistant_width: 404.0,
            terminal_height: 235.0,
            recent: Vec::new(),
            trusted: Vec::new(),
            workspaces: BTreeMap::new(),
        }
    }
}

impl Preferences {
    pub(crate) fn path(state: &Path) -> PathBuf {
        state.join("preferences.json")
    }

    pub(crate) fn load(state: &Path) -> Result<Self> {
        load_json(&Self::path(state), 512 * 1024)
    }

    pub(crate) fn save(
        &self,
        state: &Path,
        changed_workspaces: &[PathBuf],
        opened: &[PathBuf],
    ) -> Result<Self> {
        let _lock = lock_state(state, "preferences.lock")?;
        let mut saved = Self::load(state)?;
        saved.dark = self.dark;
        saved.explorer = self.explorer;
        saved.assistant = self.assistant;
        saved.terminal = self.terminal;
        saved.explorer_width = self.explorer_width;
        saved.assistant_width = self.assistant_width;
        saved.terminal_height = self.terminal_height;
        for root in changed_workspaces {
            if let Some(tabs) = self.workspaces.get(root) {
                saved.workspaces.insert(root.clone(), tabs.clone());
            }
        }
        for root in opened {
            saved.recent.retain(|path| path != root);
            saved.recent.insert(0, root.clone());
        }
        saved.recent.truncate(15);
        saved
            .workspaces
            .retain(|root, _| saved.recent.contains(root));
        save_json(&Self::path(state), &saved)?;
        Ok(saved)
    }

    pub(crate) fn set_terminal_on_startup(state: &Path, enabled: bool) -> Result<()> {
        let _lock = lock_state(state, "preferences.lock")?;
        let mut saved = Self::load(state)?;
        saved.terminal_on_startup = enabled;
        save_json(&Self::path(state), &saved)
    }

    pub(crate) fn set_check_for_app_updates(state: &Path, enabled: bool) -> Result<()> {
        let _lock = lock_state(state, "preferences.lock")?;
        let mut saved = Self::load(state)?;
        saved.check_for_app_updates = enabled;
        save_json(&Self::path(state), &saved)
    }

    pub(crate) fn set_trust(state: &Path, root: &Path, trusted: bool) -> Result<Vec<PathBuf>> {
        let _lock = lock_state(state, "preferences.lock")?;
        let mut saved = Self::load(state)?;
        saved.trusted.retain(|path| path != root);
        if trusted {
            saved.trusted.push(root.to_owned());
        }
        save_json(&Self::path(state), &saved)?;
        Ok(saved.trusted)
    }
}

pub(crate) fn lock_state(state: &Path, name: &str) -> Result<fs::File> {
    fs::create_dir_all(state)?;
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(state.join(name))?;
    file.lock()?;
    Ok(file)
}

pub fn read_limited(path: &Path, max: usize) -> Result<String> {
    let bytes = read_bytes(path, max)?;
    if bytes.contains(&0) {
        bail!("Binary file");
    }
    String::from_utf8(bytes).context("File is not UTF-8 text")
}

pub fn read_bytes(path: &Path, max: usize) -> Result<Vec<u8>> {
    let file = fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        bail!("Expected a regular file");
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > max {
        bail!("File exceeds the {} KiB limit", max / 1024);
    }
    Ok(bytes)
}

pub fn load_json<T: DeserializeOwned + Default>(path: &Path, max: usize) -> Result<T> {
    if path.exists() {
        serde_json::from_slice(&read_bytes(path, max)?)
            .with_context(|| format!("Could not read {}", path.display()))
    } else {
        Ok(T::default())
    }
}

pub fn save_json(path: &Path, value: &(impl Serialize + ?Sized)) -> Result<()> {
    save_state(path, |file| Ok(serde_json::to_writer(file, value)?))
}

pub(crate) fn save_state(
    path: &Path,
    write: impl FnOnce(&mut fs::File) -> Result<()>,
) -> Result<()> {
    let parent = path.parent().context("Missing state directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    write(temp.as_file_mut())?;
    temp.flush()?;
    temp.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_startup_defaults_on_and_keeps_an_explicit_opt_out() -> Result<()> {
        let state = tempfile::tempdir()?;
        fs::write(Preferences::path(state.path()), r#"{"terminal":false}"#)?;
        let mut stale = Preferences::load(state.path())?;
        assert!(stale.terminal_on_startup);

        Preferences::set_terminal_on_startup(state.path(), false)?;
        stale.terminal = true;
        stale.save(state.path(), &[], &[])?;
        let saved = Preferences::load(state.path())?;
        assert!(saved.terminal);
        assert!(!saved.terminal_on_startup);
        Ok(())
    }

    #[test]
    fn app_update_opt_out_survives_an_unrelated_save_from_another_window() -> Result<()> {
        let state = tempfile::tempdir()?;
        fs::write(Preferences::path(state.path()), r#"{"dark":true}"#)?;
        let mut stale = Preferences::load(state.path())?;
        assert!(stale.check_for_app_updates);

        Preferences::set_check_for_app_updates(state.path(), false)?;
        stale.dark = false;
        stale.save(state.path(), &[], &[])?;
        let saved = Preferences::load(state.path())?;
        assert!(!saved.check_for_app_updates);
        assert!(!saved.dark);

        Preferences::set_check_for_app_updates(state.path(), true)?;
        assert!(Preferences::load(state.path())?.check_for_app_updates);
        Ok(())
    }

    #[test]
    fn preference_saves_do_not_change_trust_from_another_window() -> Result<()> {
        let state = tempfile::tempdir()?;
        let workspace = state.path().join("workspace");
        let other = state.path().join("other");
        Preferences::set_trust(state.path(), &workspace, true)?;
        let mut stale = Preferences::load(state.path())?;
        Preferences::set_trust(state.path(), &workspace, false)?;
        Preferences::set_trust(state.path(), &other, true)?;
        stale.dark = false;
        stale.save(state.path(), &[], &[])?;
        let saved = Preferences::load(state.path())?;
        assert!(!saved.dark);
        assert_eq!(saved.trusted, [other]);
        Ok(())
    }
}
