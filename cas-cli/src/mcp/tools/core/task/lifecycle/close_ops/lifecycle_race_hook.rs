type Hook = Box<dyn FnOnce() + Send>;
#[derive(PartialEq)]
enum Phase { BeforeWrite, BeforeCas, BeforeHandoff, BeforePark, AfterPark }
static HOOKS: std::sync::Mutex<Vec<(String, Phase, Hook)>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn before_terminal_write(task_id: &str, hook: impl FnOnce() + Send + 'static) {
    HOOKS.lock().unwrap().push((task_id.to_string(), Phase::BeforeWrite, Box::new(hook)));
}

pub(crate) fn before_terminal_cas(task_id: &str, hook: impl FnOnce() + Send + 'static) {
    HOOKS.lock().unwrap().push((task_id.to_string(), Phase::BeforeCas, Box::new(hook)));
}

pub(crate) fn before_queue_handoff(task_id: &str, hook: impl FnOnce() + Send + 'static) {
    HOOKS.lock().unwrap().push((task_id.to_string(), Phase::BeforeHandoff, Box::new(hook)));
}

pub(crate) fn before_park(task_id: &str, hook: impl FnOnce() + Send + 'static) {
    HOOKS.lock().unwrap().push((task_id.to_string(), Phase::BeforePark, Box::new(hook)));
}

pub(crate) fn after_park(task_id: &str, hook: impl FnOnce() + Send + 'static) {
    HOOKS.lock().unwrap().push((task_id.to_string(), Phase::AfterPark, Box::new(hook)));
}

pub(super) fn fire_after_park(task_id: &str) {
    fire_at(task_id, Phase::AfterPark);
}

pub(super) fn fire_before_park(task_id: &str) {
    fire_at(task_id, Phase::BeforePark);
}

pub(crate) fn fire(task_id: &str) {
    fire_at(task_id, Phase::BeforeWrite);
}

pub(crate) fn fire_before_cas(task_id: &str) {
    fire_at(task_id, Phase::BeforeCas);
}

pub(super) fn fire_before_handoff(task_id: &str) {
    fire_at(task_id, Phase::BeforeHandoff);
}

fn fire_at(task_id: &str, at: Phase) {
    let hook = {
        let mut hooks = HOOKS.lock().unwrap();
        hooks
            .iter()
            .position(|(id, phase, _)| id == task_id && *phase == at)
            .map(|index| hooks.remove(index).2)
    };
    if let Some(hook) = hook {
        hook();
    }
}
