use std::sync::RwLock;

/// Thread-safe counter for generating unique IDs.
#[derive(Debug, Default)]
pub struct IdCounter(pub RwLock<u32>);

impl IdCounter {
    pub fn next(&self) -> u32 {
        let mut counter = self.0.write().unwrap();
        *counter += 1;
        *counter
    }
}
