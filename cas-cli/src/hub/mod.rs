//! Commander hub. Host-dependent tests exercise the same installed services as the CLI.
pub use cas_hub::hub::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub mod server {
    pub use cas_hub::hub::server::*;
    #[cfg(target_os = "linux")]
    mod theme_routes;
    mod gateway_accounts {
        mod tests;
    }
}

#[cfg(test)]
pub mod connector {
    pub use cas_hub::hub::connector::*;
    mod tests;
}

#[cfg(test)]
pub mod launch_env {
    pub use cas_hub::hub::launch_env::*;
    mod tests;
}
