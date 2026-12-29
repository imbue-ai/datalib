//! The endpoint tests of `datalib-http`, one binary: each module is one
//! endpoint or one contract, and they share a link because linking the
//! server stack is most of what a test here costs. A module that has to
//! run in a process of its own — it installs the process's only tracing
//! subscriber, or it cannot be sandboxed — is a test slice in
//! BUILD.bazel: the package's test skips it, and its own target runs it
//! alone from this same binary.

mod allowed_hosts;
mod applet;
mod auth_endpoint;
mod compact_endpoint;
mod config_init;
mod config_save_check;
mod config_upgrade;
mod dactal_csp;
mod dag_run_state;
mod data_blobs;
mod disk_cache;
mod feedback_loop;
mod lib_endpoint;
mod manage_rows;
mod map_tiles;
mod model_starts;
mod pipeline_disk;
mod pipeline_history;
mod pipeline_storage;
mod probe_endpoint;
mod read_only;
mod record_json;
mod referrer_policy;
mod remote_media;
mod request_log;
mod runs_endpoints;
mod server_log;
mod support;
mod sync_loop;
mod ui_events;
mod ui_state;
mod upgrade_on_launch;
mod watch_os;
