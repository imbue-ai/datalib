//! The kinds of row both agent-session sources write, Claude Code's and
//! Codex's (`datalib_schema::kinds`).

use datalib_schema::kinds::Kind;

/// What the harness wrote in the person's place: a notice, a reminder.
pub const HARNESS_MESSAGE: Kind = Kind::new("Harness Message");
