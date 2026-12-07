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
    pub explorer_width: f32,
    pub assistant_width: f32,
    pub terminal_height: f32,
    pub recent: Vec<PathBuf>,
    pub trusted: Vec<PathBuf>,
    pub workspaces: BTreeMap<PathBuf, WorkspaceState>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkspaceState {
    pub files: Vec<PathBuf>,
    pub active: Option<PathBuf>,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            dark: true,
            explorer: true,
            assistant: true,
            terminal: false,
            explorer_width: 238.0,
            assistant_width: 404.0,
            terminal_height: 235.0,
            recent: Vec::new(),
            trusted: Vec::new(),
            workspaces: BTreeMap::new(),
        }
    }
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
    let parent = path.parent().context("Missing state directory")?;
    fs::create_dir_all(parent)?;
    let mut temp = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(&mut temp, value)?;
    temp.flush()?;
    temp.persist(path)?;
    Ok(())
}
