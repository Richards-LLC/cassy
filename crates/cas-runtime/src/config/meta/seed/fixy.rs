use crate::config::meta::registry::ConfigRegistry;
use crate::config::meta::types::{ConfigMeta, ConfigType, Constraint};
use crate::config::meta::values::FIXY_DEFAULT_BASE_URL;

pub(super) fn register_fixy(registry: &mut ConfigRegistry) {
    registry
        .section_descriptions
        .insert("fixy", "Fixy tickets assigned to you, pulled into Cassy tasks");
    registry.register(ConfigMeta {
        key: "fixy.base_url",
        section: "fixy",
        name: "Fixy API URL",
        description: "Fixy integration API base URL. Every request sends the saved FIXY_API_KEY here, so only HTTPS (or HTTP on localhost) is accepted. Operator-only: agents cannot change it.",
        value_type: ConfigType::String,
        default: FIXY_DEFAULT_BASE_URL,
        constraint: Constraint::None,
        advanced: true,
        requires_feature: None,
        keywords: &["fixy", "tickets", "api", "url"],
        use_cases: &["Point Cassy at a Fixy test server"],
    });
    registry.register(ConfigMeta {
        key: "fixy.workspace",
        section: "fixy",
        name: "Fixy Workspace",
        description: "Fixy workspace UID this project syncs from. Empty: the workspace holding the matched project. `cas fixy workspaces` lists them.",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["fixy", "workspace", "tickets", "sync"],
        use_cases: &["Pin the Fixy workspace when names are ambiguous"],
    });
    registry.register(ConfigMeta {
        key: "fixy.project",
        section: "fixy",
        name: "Fixy Project",
        description: "Fixy project UID this project syncs. Empty: the one Fixy project whose name or slug matches this project's folder or display name; none or several matches are reported, never guessed. `cas fixy workspaces` lists them.",
        value_type: ConfigType::String,
        default: "",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["fixy", "project", "tickets", "sync"],
        use_cases: &["Map this project to a Fixy project whose name differs"],
    });
}
