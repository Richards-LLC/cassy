// Drives `cas_factory_runtime::factory::director::prompts` through hosts only this application installs.

use crate::ui::factory::director::DirectorEvent;
use crate::ui::factory::director::prompts::tests::claude;
use crate::ui::factory::director::prompts::tests::codex;
use crate::ui::factory::director::prompts::tests::default_config;
use std::collections::HashSet;
use crate::ui::factory::director::prompts::*;
use crate::ui::factory::director::prompts::tests::*;

#[test]
fn gh1124_terminal_notice_uses_real_actor_without_assignee_echo() {
    use crate::ui::factory::director::integration::host;

    host().for_each_terminal_notice(&|data, task, actor, shutdown| {
        let status = task.status;
        let inferred = DirectorEvent::TaskCompleted {
            task_id: task.id.clone(),
            task_title: task.title.clone(),
            worker: task.assignee.clone().unwrap(),
        };
        let prompt = generate_prompt(
            &inferred,
            &data,
            &data,
            "supervisor",
            &default_config(),
            claude(),
            codex(),
            &HashSet::new(),
            None,
        );
        assert!(
            prompt.is_none(),
            "{status:?} by {actor}, shutdown={shutdown}: actorless completion cannot credit the assignee or suggest assigning them: {prompt:?}"
        );
    });
}
