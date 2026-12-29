//! The render half of the `contacts` provider: a document for each card
//! and each group, and a place for each address book. The download half is
//! [`datalib_etl_contacts`]; what becomes what is TRANSLATE.md.

mod card;
mod google;
pub mod ids;
pub mod kinds;
pub mod organize;
pub mod processor;
mod vcard;
