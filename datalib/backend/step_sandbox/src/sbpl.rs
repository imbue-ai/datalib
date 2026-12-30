//! The text of the macOS hold: a Sandbox Profile Language profile for
//! `sandbox-exec`, and the `-D` parameters it reads its paths from, so no
//! path is spliced into its text. Built on every platform so its tests run
//! on every platform; only `macos.rs` starts a process with it.

use std::ffi::OsString;

use datalib_config::Network;

use crate::Writes;

/// What a process writes whatever it is held to: the null device and the
/// others a program opens for writing as it runs, and dtrace's helper,
/// which every program's loader opens at start.
const DEVICES: &[&str] = &[
    "/dev/null",
    "/dev/zero",
    "/dev/tty",
    "/dev/dtracehelper",
    "/dev/stdout",
    "/dev/stderr",
];

pub(crate) struct Profile {
    pub text: String,
    /// `-D NAME=VALUE` for each path the text names.
    pub params: Vec<(String, OsString)>,
}

impl Profile {
    /// `sandbox-exec`'s arguments before the program.
    pub fn args(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        for (name, value) in &self.params {
            let mut d = OsString::from(format!("{name}="));
            d.push(value);
            args.push("-D".into());
            args.push(d);
        }
        args.push("-p".into());
        args.push(self.text.clone().into());
        args
    }
}

/// Later rules win over earlier ones, so each refusal comes first and what
/// it lets through after, and `writes.refused` last of all, where nothing
/// overrides it. Every refusal carries `tag`, which the kernel's report of
/// it repeats.
pub(crate) fn profile(tag: &str, network: Network, writes: Option<&Writes>) -> Profile {
    let mut text = String::from("(version 1)\n(allow default)\n");
    let mut params = Vec::new();
    if network == Network::None {
        text.push_str(&format!(
            r#"(deny network* (with message "{tag}"))
(allow network* (local unix-socket))
(allow network* (remote unix-socket))
(deny network* (remote unix-socket (path-literal "/private/var/run/mDNSResponder")) (with message "{tag}"))
(deny mach-lookup (global-name "com.apple.dnssd.service") (with message "{tag}"))
"#
        ));
    }
    if let Some(w) = writes {
        let mut named = |prefix: &str, paths: &[std::path::PathBuf], filter: &str| -> String {
            paths
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let name = format!("{prefix}{i}");
                    params.push((name.clone(), p.clone().into_os_string()));
                    format!(" ({filter} (param \"{name}\"))")
                })
                .collect()
        };
        let allowed = named("WRITE", &w.allowed, "subpath");
        let refused = named("REFUSE", &w.refused, "subpath");
        let unreadable = named("UNREADABLE", &w.unreadable, "literal");
        let devices: String = DEVICES
            .iter()
            .map(|d| format!(" (literal \"{d}\")"))
            .collect();
        text.push_str(&format!(
            "(deny file-write* (with message \"{tag}\"))\n\
             (allow file-write*{devices} (subpath \"/dev/fd\"){allowed})\n"
        ));
        if !refused.is_empty() {
            text.push_str(&format!(
                "(deny file-write*{refused} (with message \"{tag}\"))\n"
            ));
        }
        if !unreadable.is_empty() {
            text.push_str(&format!(
                "(deny file-read-data{unreadable} (with message \"{tag}\"))\n"
            ));
        }
    }
    Profile { text, params }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn writes() -> Writes {
        Writes {
            allowed: vec![PathBuf::from("/lib/a \"b\"/step"), PathBuf::from("/tmp/t")],
            refused: vec![PathBuf::from("/lib/config.toml")],
            unreadable: vec![PathBuf::from("/lib/system/api-token")],
            ..Writes::default()
        }
    }

    /// A path reaches the profile only as a parameter, so a quote or a
    /// parenthesis in a folder's name cannot change what it says.
    #[test]
    fn a_path_is_a_parameter_never_text() {
        let p = profile("t", Network::Any, Some(&writes()));
        assert!(!p.text.contains("/lib/"), "{}", p.text);
        let names: Vec<&str> = p.params.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["WRITE0", "WRITE1", "REFUSE0", "UNREADABLE0"]);
        assert_eq!(p.params[0].1, OsString::from("/lib/a \"b\"/step"));
        assert!(
            p.text.contains("(subpath (param \"WRITE0\"))"),
            "{}",
            p.text
        );
        let args = p.args();
        assert_eq!(args[0], "-D");
        assert_eq!(args[1], "WRITE0=/lib/a \"b\"/step");
        assert_eq!(args[args.len() - 2], "-p");
    }

    /// What is always refused comes after what is allowed, so no allowed
    /// folder that holds it lets it through; and every refusal is tagged.
    #[test]
    fn what_is_refused_wins_over_what_is_allowed() {
        let text = profile("TAG", Network::None, Some(&writes())).text;
        let allow = text.find("(allow file-write*").unwrap();
        let refuse = text
            .find("(deny file-write* (subpath (param \"REFUSE0\"))")
            .unwrap();
        assert!(allow < refuse, "{text}");
        for line in text.lines().filter(|l| l.starts_with("(deny")) {
            assert!(line.contains("(with message \"TAG\")"), "{line}");
        }
    }

    /// The network and the writes are held apart: a step with the network
    /// still has its writes held, and one held only to no network names no
    /// file rule.
    #[test]
    fn network_and_writes_are_held_apart() {
        let any = profile("t", Network::Any, Some(&writes())).text;
        assert!(!any.contains("network"), "{any}");
        assert!(any.contains("file-write*"), "{any}");
        let none = profile("t", Network::None, None).text;
        assert!(none.contains("(deny network*"), "{none}");
        assert!(!none.contains("file-"), "{none}");
    }
}
