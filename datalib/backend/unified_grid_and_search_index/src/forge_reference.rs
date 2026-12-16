//! A pull request, merge request or issue as people write one: a
//! repository's name and a number (`enterprise/warp-core#1701`,
//! `warp-core#1701`, GitLab's `warp-core!1701`), the number alone
//! (`#1701`), or a link to it. Texts name one thing in all of these ways,
//! so a search for any of them looks for each.

/// What a forge puts between a repository and a number in a link.
const IN_LINKS: &[&str] = &["pull", "issues", "merge_requests"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForgeReference {
    /// The repository, as far as it was written; empty for `#1701`.
    repository: String,
    number: String,
}

/// `word` as the reference it is, when it is one whole.
pub fn parse(word: &str) -> Option<ForgeReference> {
    of_link(word).or_else(|| of_name(word))
}

fn of_name(word: &str) -> Option<ForgeReference> {
    let (repository, number) = word.rsplit_once(['#', '!'])?;
    let segment = |s: &str| {
        s.chars().any(char::is_alphanumeric)
            && s.chars()
                .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    let named = match repository {
        "" => word.starts_with('#'),
        written => written.split('/').all(segment),
    };
    (named && is_number(number)).then(|| ForgeReference {
        repository: repository.to_string(),
        number: number.to_string(),
    })
}

/// A link, with or without its scheme, to the thing or to a part of it (a
/// comment, the files it changes).
fn of_link(word: &str) -> Option<ForgeReference> {
    let link = word.split_once("://").map_or(word, |(_, rest)| rest);
    let (host, path) = link.split_once('/')?;
    if !host.contains('.') {
        return None;
    }
    let path = path.split(['?', '#']).next()?;
    // GitLab writes `-` between a project and what is in it.
    let parts: Vec<&str> = path.split('/').filter(|p| *p != "-").collect();
    let at = parts.iter().position(|p| IN_LINKS.contains(p))?;
    let number = parts.get(at + 1).filter(|n| is_number(n))?;
    (at >= 2).then(|| ForgeReference {
        repository: parts[..at].join("/"),
        number: number.to_string(),
    })
}

fn is_number(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

impl ForgeReference {
    /// Each way a text writes it, as words in order: the keyword index
    /// drops punctuation, so `warp-core#1701` and `warp-core!1701` are the
    /// same three words.
    pub fn phrases(&self) -> Vec<String> {
        let Self { repository, number } = self;
        if repository.is_empty() {
            return vec![number.clone()];
        }
        std::iter::once(format!("{repository} {number}"))
            .chain(
                IN_LINKS
                    .iter()
                    .map(|kind| format!("{repository} {kind} {number}")),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(word: &str) -> Option<(String, String)> {
        parse(word).map(|r| (r.repository, r.number))
    }

    #[test]
    fn a_reference_is_read_however_it_is_written() {
        let full = Some(("enterprise/warp-core".to_string(), "1701".to_string()));
        for word in [
            "enterprise/warp-core#1701",
            "enterprise/warp-core!1701",
            "https://github.com/enterprise/warp-core/pull/1701",
            "github.com/enterprise/warp-core/pull/1701/files",
            "https://github.com/enterprise/warp-core/issues/1701#issuecomment-5",
            "https://gitlab.com/enterprise/warp-core/-/merge_requests/1701?tab=diffs",
        ] {
            assert_eq!(read(word), full, "{word}");
        }
        assert_eq!(
            read("warp-core#1701"),
            Some(("warp-core".into(), "1701".into()))
        );
        assert_eq!(read("#1701"), Some((String::new(), "1701".into())));
    }

    #[test]
    fn what_is_no_reference_is_left_alone() {
        for word in [
            "warp-core",
            "#bridge",
            "#",
            "!1701",
            "warp-core#",
            "warp-core#17a",
            "wow!!1",
            "/#1701",
            "1701",
            "https://github.com/enterprise/warp-core",
            "https://github.com/enterprise/warp-core/pull/new",
            "https://example.com/pull/1701",
            "enterprise/warp-core/pull/1701",
            "https://example.com/page#1701",
        ] {
            assert_eq!(read(word), None, "{word}");
        }
    }
}
