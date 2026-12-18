use super::events::Setting;

pub(crate) fn editor_aliases(profile: &str) -> &'static [(&'static str, &'static str)] {
    match profile {
        "claude" => &[("effort", "reasoning")],
        "grok" => &[
            ("m", "model"),
            ("effort", "reasoning"),
            ("session-info", "status"),
        ],
        "opencode" => &[("models", "model")],
        _ => &[],
    }
}

fn canonical_command<'a>(profile: &str, name: &'a str) -> &'a str {
    editor_aliases(profile)
        .iter()
        .find_map(|(alias, target)| (*alias == name).then_some(*target))
        .unwrap_or(name)
}

pub(crate) fn provider_owns(advertised: &[(String, String)], name: &str) -> bool {
    advertised.iter().any(|(command, _)| {
        command
            .split_ascii_whitespace()
            .next()
            .is_some_and(|word| word.eq_ignore_ascii_case(name))
    })
}

pub(crate) fn resolve_editor_command<'a>(
    profile: &str,
    advertised: &[(String, String)],
    name: &'a str,
) -> Option<&'a str> {
    name.strip_prefix("oxide:")
        .or_else(|| (!provider_owns(advertised, name)).then(|| canonical_command(profile, name)))
}

pub(crate) const EDITOR_COMMANDS: &[(&str, &str)] = &[
    ("ide-context", "Toggle automatic editor context"),
    ("status", "Show the selected agent and session details"),
    ("rename", "Rename this conversation in Oxide"),
    (
        "review",
        "Review workspace changes or compare with a branch",
    ),
    ("model", "Choose a model"),
    ("reasoning", "Choose a reasoning effort"),
    ("fast", "Change response speed"),
    ("fork", "Branch this conversation"),
];

pub(crate) fn split_command(text: &str) -> Option<(&str, &str)> {
    let text = text.trim().strip_prefix('/')?;
    let (name, argument) = text.split_once(char::is_whitespace).unwrap_or((text, ""));
    (!name.is_empty()).then_some((name, argument.trim()))
}

pub(crate) fn model_category(setting: &Setting) -> &str {
    if setting.id == "fast" && setting.category.is_empty() {
        "speed"
    } else {
        &setting.category
    }
}

pub(crate) fn model_setting<'a>(settings: &'a [Setting], command: &str) -> Option<&'a Setting> {
    let category = match command {
        "model" => "model",
        "reasoning" => "thought_level",
        "fast" => "speed",
        _ => return None,
    };
    settings
        .iter()
        .find(|setting| model_category(setting) == category)
}

#[derive(Clone, Copy)]
pub(crate) struct AvailableCommands {
    pub ready: bool,
    pub fork: bool,
}

pub(crate) fn editor_command(
    name: &str,
    available: AvailableCommands,
    settings: &[Setting],
) -> bool {
    match name {
        "ide-context" | "status" => true,
        "rename" | "review" => available.ready,
        "fork" => available.ready && available.fork,
        _ => available.ready && model_setting(settings, name).is_some(),
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_editor_command;

    #[test]
    fn agent_commands_take_precedence_over_editor_commands() {
        let advertised = [("review".into(), "Run a project review".into())];
        assert_eq!(
            resolve_editor_command("opencode", &advertised, "review"),
            None
        );
        assert_eq!(
            resolve_editor_command("opencode", &advertised, "oxide:review"),
            Some("review")
        );
        assert_eq!(
            resolve_editor_command("grok", &[], "effort"),
            Some("reasoning")
        );
    }
}
