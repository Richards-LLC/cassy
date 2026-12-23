//! An ejection from the merge queue after a delivery was rejected twice.

use super::worker_attention_tests::{record_bound_rejection, record_bound_verdict, register_supervisor};
use super::*;
use cas_types::{Agent, AgentRole};
