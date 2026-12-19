use crate::config::meta::registry::ConfigRegistry;
use crate::config::meta::types::{ConfigMeta, ConfigType, Constraint};

pub(super) fn register_skills(registry: &mut ConfigRegistry) {
    registry.register(ConfigMeta {
        key: "skills.optional",
        section: "skills",
        name: "Optional Builtin Skills",
        description: "Comma-separated optional builtin skill ids to enable for project sync (or user-level sync in ~/.cas/config.toml) even when stack detection does not select them.",
        value_type: ConfigType::StringList,
        default: "",
        constraint: Constraint::None,
        advanced: false,
        requires_feature: None,
        keywords: &["skills", "optional", "fallow", "frontend", "drawing", "playwright", "stack", "project"],
        use_cases: &[
            "Enable fallow in a JavaScript or TypeScript repository without package metadata",
            "Enable cas-playwright-debug when Playwright Test lives outside the root package.json",
            "Enable cas-frontend-engineering for a project or user-level install without root frontend stack detection",
            "Enable cas-technical-drawing for CAD and orthographic shop-drawing workflows",
        ],
    });
}
