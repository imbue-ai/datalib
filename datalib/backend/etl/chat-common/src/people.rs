//! Who the account that holds a chat goes by, as a provider tells
//! chat-common (`NormalizedChat::account_handles`). Everyone else a chat names is
//! on its rows' `people`, with the name shown beside them; the index
//! weighs those names (docs/dev/contacts.md §"How much someone wrote").

use datalib_handle::Handle;

/// The account's handles for a source that shows its owner as "Me"
/// (`AuthorKind::Account`): `me:self` and the address its account label
/// holds, which are then one person. None when the label is not an
/// address.
pub fn stand_in_account(label: Option<&str>) -> Vec<Handle> {
    match label.and_then(Handle::email) {
        Some(address) => vec![Handle::me(), address],
        None => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stand_in_account_is_me_and_its_address() {
        let handles: Vec<String> = stand_in_account(Some("picard@enterprise.org"))
            .iter()
            .map(|h| h.as_str().to_string())
            .collect();
        assert_eq!(handles, ["me:self", "email:picard@enterprise.org"]);
        assert!(stand_in_account(Some("Jean-Luc Picard")).is_empty());
        assert!(stand_in_account(None).is_empty());
    }
}
