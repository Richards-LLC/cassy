//! `cloud` peer coordination through the `cas` application: tests whose code
//! path reaches the application's hooks, or that compare against its own
//! services, one file per `cas_workflow::cloud` module.

mod epic_split;
mod peer_mailbox;
mod peer_mailbox_runtime;
mod peer_mailbox_user_scope;
mod peer_transcript;
mod peers_detail;
mod peers_session_start;
