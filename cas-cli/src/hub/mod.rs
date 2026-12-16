//! Commander hub. Host-dependent tests exercise the same installed services as the CLI.
pub use cas_hub::hub::*;

#[cfg(test)]
mod tests;

#[cfg(test)]
pub mod server {
    pub use cas_hub::hub::server::*;
    mod upstream_unavailable_tests;
    #[cfg(target_os = "linux")]
    mod theme_routes;
    mod composer_upload {
        mod tests;
    }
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

#[cfg(test)]
pub mod observation {
    pub use cas_hub::hub::observation::*;
    mod tests;
}

#[cfg(test)]
pub mod idle_sync {
    pub use cas_hub::hub::idle_sync::*;
    mod tests;
}
