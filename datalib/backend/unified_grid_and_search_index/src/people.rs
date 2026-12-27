//! Who a handle is, as the index knows it, one account per source,
//! ranked. A source that is about people (an address book, LinkedIn, a
//! chat source's `People`) has a card for them, and the card comes first.
//! A source that only showed the handle beside a message has no record
//! of the person: its account is the names its rows showed, weighed here.
//! Among those, the one where they wrote the most comes first. The
//! contacts app's own answer ranks above all of these, and is joined in by
//! the UI, never here.
//!
//! How much someone wrote is the grid's rows, the one count: what `from:`
//! finds (docs/dev/contacts.md §"How much someone wrote"). A name the
//! handle wrote under counts before one others called it, and the name
//! written under most comes first, so one message, forged or not, cannot
//! rename a person.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use datalib_contact_schema::{ContactHandle, ContactKind, NormalizedContact, Seen};
use datalib_handle::Handle;
use serde::Serialize;

/// A card's record of a person, reached through one of its handles.
#[derive(Clone)]
pub struct HandleRow {
    pub handle: String,
    pub contact: NormalizedContact,
}

/// How many of one source's rows showed a handle under one name.
#[derive(Clone, Debug)]
pub struct ShownRow {
    pub handle: String,
    pub source_id: String,
    /// `None` for rows that showed the handle with no name.
    pub name: Option<String>,
    /// The rows are ones the handle wrote, not ones that named it.
    pub wrote: bool,
    pub rows: u64,
}

/// How much one handle wrote in one source: its rows there, and the
/// newest one's stamp.
pub type Authored = HashMap<(String, String), Seen>;

/// A source's account of a person, with how much of that source they
/// wrote, as `POST /people` answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Counted {
    #[serde(flatten)]
    pub contact: NormalizedContact,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen: Option<Seen>,
    /// For ranking: the account is a card.
    #[serde(skip)]
    card: bool,
}

/// What the index read about some people.
#[derive(Default)]
pub struct PeopleRows {
    /// The handles asked about.
    pub asked: Vec<String>,
    /// The cards holding each handle.
    pub holding: Vec<HandleRow>,
    /// The names each handle asked about was shown under, by source, and
    /// those of every account handle of a source where one asked about is
    /// the account's.
    pub shown: Vec<ShownRow>,
    /// Every source's account handles, `(handle, source_id)`.
    pub accounts: Vec<(String, String)>,
    /// For a number asked about, the cards that write it without its
    /// country code, or hold a full number it may be where it has none
    /// itself: a likely match, by its digits alone.
    pub same_digits: Vec<HandleRow>,
    /// The card of each contact's page, for the page's id.
    pub pages: Vec<HandleRow>,
    /// Every full number any of these cards' numbers may be.
    pub full_numbers: Vec<Handle>,
    /// How much each of these handles wrote in each source.
    pub authored: Authored,
}

/// Who each handle and each contact's page is, as `POST /people` answers.
#[derive(Debug, Default, Serialize)]
pub struct People {
    /// Each handle's accounts, ranked. One no source mentions is absent.
    pub people: BTreeMap<String, Vec<Counted>>,
    /// Each number's cards that may be the same by its digits.
    pub same_digits: BTreeMap<String, Vec<Counted>>,
    /// Each contact's page, by its id.
    pub pages: BTreeMap<String, Counted>,
    /// Each number a card above writes without its country code, as it
    /// wrote it, with the full numbers a source knows that it may be.
    pub full_numbers: BTreeMap<String, Vec<Handle>>,
}

impl People {
    pub fn of(rows: PeopleRows) -> Self {
        let mut full_numbers = BTreeMap::new();
        for row in [&rows.holding, &rows.same_digits, &rows.pages]
            .into_iter()
            .flatten()
        {
            for h in &row.contact.handles {
                let Some(digits) = h.home_digits() else {
                    continue;
                };
                let may_be: Vec<Handle> = rows
                    .full_numbers
                    .iter()
                    .filter(|full| full.may_be(&digits))
                    .cloned()
                    .collect();
                if !may_be.is_empty() {
                    full_numbers.insert(h.value.clone(), may_be);
                }
            }
        }
        let mut people = cards(rows.holding, &rows.authored);
        let shown = shown_in_sources(
            &rows.asked,
            &rows.shown,
            &people,
            &rows.accounts,
            &rows.authored,
        );
        for (handle, shown) in shown {
            people.entry(handle).or_default().extend(shown);
        }
        for accounts in people.values_mut() {
            accounts.sort_by(|a, b| {
                rank(a)
                    .cmp(&rank(b))
                    .then_with(|| a.contact.source_id.cmp(&b.contact.source_id))
            });
        }
        Self {
            people,
            same_digits: cards(rows.same_digits, &rows.authored),
            pages: cards(rows.pages, &rows.authored)
                .into_iter()
                .filter_map(|(page, cards)| Some((page, cards.into_iter().next()?)))
                .collect(),
            full_numbers,
        }
    }
}

/// The cards reached by digits a number ends in, each given the handles
/// of `numbers` its own digits may be, less any the card holds outright.
pub fn for_each_number(numbers: &[Handle], by_digits: Vec<HandleRow>) -> Vec<HandleRow> {
    by_digits
        .iter()
        .flat_map(|row| {
            numbers
                .iter()
                .filter(|number| number.may_be(&row.handle) && !row.contact.holds(number))
                .map(|number| HandleRow {
                    handle: number.as_str().to_string(),
                    ..row.clone()
                })
        })
        .collect()
}

/// The cards holding a full number, each given the handles of `local`,
/// written without a country code, that the number may be.
pub fn for_each_local_number(local: &[Handle], of_full: Vec<HandleRow>) -> Vec<HandleRow> {
    of_full
        .iter()
        .filter_map(|row| Some((row, Handle::parse(&row.handle)?)))
        .flat_map(|(row, full)| {
            local
                .iter()
                .filter(move |h| full.may_be(h.value()) && !row.contact.holds(h))
                .map(move |h| HandleRow {
                    handle: h.as_str().to_string(),
                    ..row.clone()
                })
        })
        .collect()
}

/// Each handle's cards, with how much of its source each card's handles
/// wrote, its names those that are names.
fn cards(rows: Vec<HandleRow>, authored: &Authored) -> BTreeMap<String, Vec<Counted>> {
    let mut out: BTreeMap<String, Vec<Counted>> = BTreeMap::new();
    for HandleRow {
        handle,
        mut contact,
    } in rows
    {
        contact.names = own_names(&handle, &contact);
        let seen = seen_in_source(&contact, authored);
        out.entry(handle).or_default().push(Counted {
            contact,
            seen,
            card: true,
        });
    }
    out
}

/// Each asked handle's account in each source that showed it and has no
/// card holding it: the names its rows showed, those it wrote under first.
/// Where the handle is one of the source's account handles, the account
/// is every one of them, marked as such, named by all their rows.
fn shown_in_sources(
    asked: &[String],
    shown: &[ShownRow],
    cards: &BTreeMap<String, Vec<Counted>>,
    accounts: &[(String, String)],
    authored: &Authored,
) -> BTreeMap<String, Vec<Counted>> {
    let mut account_of: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (handle, source) in accounts {
        account_of.entry(source).or_default().insert(handle);
    }
    // For each (handle, source) the rows showed: each name, with the rows
    // the handle wrote under it and the rows that called it that.
    let mut names: BTreeMap<(&str, &str), BTreeMap<&str, Weight>> = BTreeMap::new();
    for row in shown {
        let weights = names.entry((&row.handle, &row.source_id)).or_default();
        // `Will Riker <riker@…>` beside riker@… names `Will Riker`.
        let name = row
            .name
            .as_deref()
            .map(|n| match Handle::parse(&row.handle) {
                Some(h) => h.name_in(n),
                None => n.trim(),
            });
        let Some(name) = name.filter(|n| !n.is_empty()) else {
            continue;
        };
        let w = weights.entry(name).or_default();
        if row.wrote {
            w.wrote += row.rows;
        } else {
            w.called += row.rows;
        }
    }
    let asked: BTreeSet<&str> = asked.iter().map(String::as_str).collect();
    let mut out: BTreeMap<String, Vec<Counted>> = BTreeMap::new();
    for &(handle, source) in names.keys() {
        let carded = cards
            .get(handle)
            .is_some_and(|cs| cs.iter().any(|c| c.contact.source_id == source));
        if !asked.contains(handle) || carded {
            continue;
        }
        let account = account_of.get(source).filter(|a| a.contains(handle));
        let held: Vec<&str> = match account {
            Some(all) => all.iter().copied().collect(),
            None => vec![handle],
        };
        let mut weights: BTreeMap<&str, Weight> = BTreeMap::new();
        for h in &held {
            for (name, w) in names.get(&(*h, source)).into_iter().flatten() {
                let into = weights.entry(name).or_default();
                into.wrote += w.wrote;
                into.called += w.called;
            }
        }
        let mut contact = NormalizedContact::new(source, held[0], ContactKind::Person);
        contact.handles = held
            .iter()
            .filter_map(|h| Handle::parse(h))
            .map(ContactHandle::of)
            .collect();
        contact.account = account.is_some();
        let mut ranked: Vec<(&str, Weight)> = weights.into_iter().collect();
        // The most written under first, so a name only others used comes
        // after every name the handle wrote under; then the most called;
        // a tie by the name itself, so the answer does not hang on the
        // order the rows were read in.
        ranked.sort_by(|(a, wa), (b, wb)| {
            wb.wrote
                .cmp(&wa.wrote)
                .then(wb.called.cmp(&wa.called))
                .then_with(|| a.cmp(b))
        });
        contact.names = ranked.into_iter().map(|(n, _)| n.to_string()).collect();
        contact.names = own_names(handle, &contact);
        let seen = seen_in_source(&contact, authored);
        out.entry(handle.to_string()).or_default().push(Counted {
            contact,
            seen,
            card: false,
        });
    }
    out
}

/// The rows that showed a handle under one name.
#[derive(Default, Clone, Copy)]
struct Weight {
    /// The handle wrote them.
    wrote: u64,
    /// They named the handle: addressed, mentioned, reacted.
    called: u64,
}

/// How much of its source the account's handles wrote; `None` for nothing.
fn seen_in_source(contact: &NormalizedContact, authored: &Authored) -> Option<Seen> {
    let mut seen: Option<Seen> = None;
    for h in contact.handles.iter().filter_map(|h| h.handle.as_ref()) {
        let key = (h.as_str().to_string(), contact.source_id.clone());
        let Some(wrote) = authored.get(&key) else {
            continue;
        };
        seen = Some(match seen {
            None => wrote.clone(),
            Some(s) => Seen {
                items: s.items + wrote.items,
                last_at: s.last_at.max(wrote.last_at.clone()),
            },
        });
    }
    seen.filter(|s| s.items > 0)
}

/// The names that are names: one that reads as an address or another
/// handle the account does not hold (`"picard@enterprise.org"
/// <q@continuum.test>`) would draw the person as someone else.
fn own_names(handle: &str, contact: &NormalizedContact) -> Vec<String> {
    let held = |h: &Handle| h.as_str() == handle || contact.holds(h);
    contact
        .names
        .iter()
        .filter(|name| !Handle::spelled_by(name).is_some_and(|h| !held(&h)))
        .cloned()
        .collect()
}

/// Lower ranks first: a card, then the source where they wrote the most.
fn rank(c: &Counted) -> (bool, std::cmp::Reverse<u64>) {
    let items = c.seen.as_ref().map_or(0, |s| s.items);
    (!c.card, std::cmp::Reverse(items))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(source: &str, key: &str, name: &str, handles: &[&str]) -> NormalizedContact {
        let mut c = NormalizedContact::new(source, key, ContactKind::Person);
        c.names = vec![name.to_string()];
        c.handles = handles
            .iter()
            .map(|h| ContactHandle::of(Handle::parse(h).unwrap()))
            .collect();
        c
    }

    fn holding(handle: &str, contact: NormalizedContact) -> HandleRow {
        HandleRow {
            handle: handle.to_string(),
            contact,
        }
    }

    /// `rows` rows of `source` that showed `handle` under `name`, written
    /// by it or not.
    fn shown(handle: &str, source: &str, name: Option<&str>, wrote: bool, rows: u64) -> ShownRow {
        ShownRow {
            handle: handle.to_string(),
            source_id: source.to_string(),
            name: name.map(str::to_string),
            wrote,
            rows,
        }
    }

    fn wrote(entries: &[(&str, &str, u64, &str)]) -> Authored {
        entries
            .iter()
            .map(|(h, source, items, at)| {
                let seen = Seen {
                    items: *items,
                    last_at: Some(at.to_string()),
                };
                ((h.to_string(), source.to_string()), seen)
            })
            .collect()
    }

    fn of(holding: Vec<HandleRow>, shown: Vec<ShownRow>, authored: Authored) -> People {
        let asked = holding
            .iter()
            .map(|r| r.handle.clone())
            .chain(shown.iter().map(|r| r.handle.clone()))
            .collect();
        People::of(PeopleRows {
            asked,
            holding,
            shown,
            authored,
            ..Default::default()
        })
    }

    fn names<'a>(people: &'a People, handle: &str, source: &str) -> Vec<&'a str> {
        people.people[handle]
            .iter()
            .find(|c| c.contact.source_id == source)
            .unwrap_or_else(|| panic!("no account of {handle} in {source}"))
            .contact
            .names
            .iter()
            .map(String::as_str)
            .collect()
    }

    /// A source that only showed a handle gives one account, its names
    /// the ones the rows showed and its count the grid's rows by the
    /// handle in that source.
    #[test]
    fn one_account_per_source_counted_from_the_grid() {
        let h = "email:riker@enterprise.org";
        let got = of(
            Vec::new(),
            vec![
                shown(h, "mail", Some("Will Riker"), true, 2),
                shown(h, "mail", Some("Number One"), true, 3),
            ],
            wrote(&[(h, "mail", 5, "2369-05-01"), (h, "slack", 9, "2370-01-01")]),
        );
        assert_eq!(names(&got, h, "mail"), ["Number One", "Will Riker"]);
        assert_eq!(got.people[h].len(), 1, "slack never showed the handle");
        assert_eq!(
            got.people[h][0].seen,
            Some(Seen {
                items: 5,
                last_at: Some("2369-05-01".into())
            }),
            "this source's rows only"
        );
    }

    #[test]
    fn a_card_outranks_what_chats_showed_and_chats_rank_by_volume() {
        let h = "tel:+15550101010";
        let book = card("address_book", "Bridge#troi", "Deanna Troi", &[h]);
        let got = of(
            vec![holding(h, book)],
            vec![
                shown(h, "whatsapp", Some("Deanna"), true, 1),
                shown(h, "signal", Some("Counselor"), true, 9),
            ],
            wrote(&[(h, "whatsapp", 1, "a"), (h, "signal", 9, "b")]),
        );
        let order: Vec<&str> = got.people[h]
            .iter()
            .map(|c| c.contact.source_id.as_str())
            .collect();
        assert_eq!(order, ["address_book", "signal", "whatsapp"]);
    }

    /// A source with a card for the person is the card alone: the names
    /// its chats showed beside the handle do not make a second account.
    #[test]
    fn a_source_with_a_card_for_the_handle_is_the_card() {
        let h = "slack:T1/U_PICARD";
        let profile = card("slack", h, "Jean-Luc Picard", &[h]);
        let got = of(
            vec![holding(h, profile)],
            vec![shown(h, "slack", Some("Picard"), true, 4)],
            Authored::new(),
        );
        assert_eq!(got.people[h].len(), 1);
        assert_eq!(names(&got, h, "slack"), ["Jean-Luc Picard"]);
    }

    /// One forged message in a mailbox (a spam folder's) must not rename
    /// the sender: ten messages under the real name outweigh one under
    /// another, and a name others called them, however often, comes after
    /// every name they wrote under.
    #[test]
    fn one_message_cannot_rename_a_sender() {
        let h = "email:riker@enterprise.org";
        let got = of(
            Vec::new(),
            vec![
                shown(h, "mail", Some("PAY INVOICE NOW - Riker"), true, 1),
                shown(h, "mail", Some("Number One"), false, 40),
                shown(h, "mail", Some("William Riker"), true, 10),
            ],
            Authored::new(),
        );
        assert_eq!(
            names(&got, h, "mail"),
            ["William Riker", "PAY INVOICE NOW - Riker", "Number One"]
        );
    }

    /// A tie is settled by the name, not by which row came back first.
    #[test]
    fn a_tie_does_not_hang_on_row_order() {
        let h = "email:riker@enterprise.org";
        let a = || shown(h, "mail", Some("Will Riker"), true, 2);
        let b = || shown(h, "mail", Some("Number One"), true, 2);
        let one = of(Vec::new(), vec![a(), b()], Authored::new());
        let other = of(Vec::new(), vec![b(), a()], Authored::new());
        assert_eq!(names(&one, h, "mail"), names(&other, h, "mail"));
        assert_eq!(names(&one, h, "mail"), ["Number One", "Will Riker"]);
    }

    /// The handles a source names as its account's are one person there,
    /// marked as the account and named by the rows of each, whichever of
    /// them is asked about; another source's account handles are not tied
    /// to them, and one not asked about gets no answer of its own.
    #[test]
    fn a_sources_account_handles_are_one_person() {
        let me = "me:self";
        let picard = "email:picard@enterprise.org";
        let got = People::of(PeopleRows {
            asked: vec![me.into(), picard.into()],
            shown: vec![
                shown(me, "claude", Some("Me"), true, 3),
                shown(picard, "claude", None, false, 2),
                shown(me, "sms", None, false, 1),
                shown("tel:+12025550100", "sms", Some("Picard"), true, 1),
            ],
            accounts: vec![
                (me.into(), "claude".into()),
                (picard.into(), "claude".into()),
                (me.into(), "sms".into()),
                ("tel:+12025550100".into(), "sms".into()),
            ],
            ..Default::default()
        });
        let handles = |c: &Counted| -> Vec<String> {
            c.contact
                .handles
                .iter()
                .filter_map(|h| h.handle.as_ref().map(|h| h.as_str().to_string()))
                .collect()
        };
        let in_claude: Vec<&Counted> = [me, picard]
            .iter()
            .map(|h| {
                got.people[*h]
                    .iter()
                    .find(|c| c.contact.source_id == "claude")
                    .unwrap()
            })
            .collect();
        for c in &in_claude {
            assert!(c.contact.account);
            assert_eq!(handles(c), [picard, me]);
            assert_eq!(c.contact.key, picard, "one key, whichever was asked");
            assert_eq!(c.contact.names, ["Me"], "the name me:self wrote under");
        }
        let sms = got.people[me]
            .iter()
            .find(|c| c.contact.source_id == "sms")
            .unwrap();
        assert_eq!(handles(sms), [me, "tel:+12025550100"]);
        assert_eq!(sms.contact.names, ["Picard"]);
        assert!(!got.people.contains_key("tel:+12025550100"), "not asked");
    }

    /// A name that is someone else's address is not a name: a stranger
    /// shown as `"picard@enterprise.org" <q@continuum.test>` must not be
    /// labelled as the account owner. The handle's own address, or
    /// another the card holds, may stand as a name.
    #[test]
    fn a_name_that_is_another_handle_is_dropped() {
        let q = "email:q@continuum.test";
        let got = of(
            Vec::new(),
            [
                "picard@enterprise.org",
                "mailto:picard@enterprise.org",
                "+1 202 555 0101",
                "q@continuum.test",
            ]
            .iter()
            .map(|n| shown(q, "mail", Some(n), true, 25))
            .collect(),
            Authored::new(),
        );
        assert_eq!(names(&got, q, "mail"), ["q@continuum.test"]);

        let troi = "email:troi@enterprise.org";
        let book = card(
            "book",
            "Bridge#troi",
            "deanna@betazed.test",
            &[troi, "email:deanna@betazed.test"],
        );
        let got = of(vec![holding(troi, book)], Vec::new(), Authored::new());
        assert_eq!(
            names(&got, troi, "book"),
            ["deanna@betazed.test"],
            "a handle it holds"
        );
    }
}
