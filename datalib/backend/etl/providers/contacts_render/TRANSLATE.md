# Contacts: what becomes what

One document per card, drawn by
[contact-common](../../contact-common/README.md): each vCard of a row of
`contacts`, and each Google contact and label. An address book and a
category are places.

## Incrementality

[`organize.rs`](src/organize.rs) is five functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md), and the two
tables they share:

| function | once for each | makes |
|---|---|---|
| `read` | raw row that holds cards | a row of `organize_cards` for each |
| `file` | row of `contacts` or `google_people` | a row of `organize_filed` for each member a group names and each category a card does |
| `card` | node in `organize_cards` | the document, a person's or a group's |
| `book` | row of `addressbooks`, and each one a card is in | the address book |
| `category` | category in `organize_filed` | a group with no card of its own |

| table | one row for | what it answers |
|---|---|---|
| `organize_cards` | each card of a raw row | which rows hold this card, and what a group's page shows of a member |
| `organize_filed` | each time a card is put in a group | which groups a card is in, and who is in a group |

A renamed person builds their own card and the groups that list them; a
renamed group, its own page and its members' cards.

## Cards

- A vCard with a `UID` is one card for the source, whichever address
  books hold it. Its page is what the first book by id says; it is filed
  under the others too, and the page names each whose copy differs. One
  with no `UID` is its own book's.
- A row may hold several vCards, as a `.vcf` export does. One with no
  `UID` takes the row's, the second `<uid>:1`.
- A group is `KIND:group` or Apple's `X-ADDRESSBOOKSERVER-KIND:group`. Its
  page lists its members, each as their own card names them, and one that
  is no card as the group writes it.
- `CATEGORIES`, but `myContacts`, are categories.
- A photo links where the ingest step's blob store holds it. One it lacks
  is a problem on the card.

## Google

| in Google | in Datalib |
|---|---|
| a contact | a card, keyed by its resource name (`people/c…`) |
| a label (`USER_CONTACT_GROUP`) | a group's card, which lists who is in it |
| a group of Google's own, such as `starred` | a category; `myContacts`, which is every contact, is none |
| the contact's own `updateTime` | when it was last changed |

A card links to Google Contacts, as the account the download is signed in as.
Which fields are read is [`google.rs`](src/google.rs).

## Nodes

| node | kind | keyed by |
|---|---|---|
| a card | `Contact` | its `UID`, or its book and row where it has none |
| a group | `Contact Group` | the same, or its book and name for a category |
| an address book | `Address Book` | its `addressbooks` row |
