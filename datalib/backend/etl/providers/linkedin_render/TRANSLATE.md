# LinkedIn render

One document per conversation, per post the account wrote or commented
on, and per connection, and one page of skills.

## Incrementality

[`organize.rs`](src/organize.rs) is a list of functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md). The first two
are there once for each of the five CSVs of messages: a function has at
most three tables to run over, and a helper table one function that
writes it.

| function | once for each | makes |
|---|---|---|
| `messages`, … | row of `messages`, … | the message, and a row of `organize_messages_by_chat`, …: its conversation |
| `messages_chat`, … | `chat` in `organize_messages_by_chat`, … | the conversation's own node |
| `said` | row of `shares`, row of `comments` | the post or comment, and a row of `organize_on_posts`: which post it is on |
| `left_out` | `post` in `organize_on_posts` | what stands for a post the export does not hold |
| `post` | `post` in `organize_on_posts` | the post's own node |
| `connection` | row of `connections` | the connection's card |
| `people` | one | the place every card is in |
| `skill` | row of `skills` | the skill |
| `skills` | one | the page the skills are on |
| `not_shown` | one | the warning that counts the rows no page shows |

A CSV's row is one JSON object, so which conversation a message is in and
which post a comment is on are known only once the row is read: that is
what the helper tables are for.

## What a conversation and a post are

- **A conversation** is a `CONVERSATION ID` of one CSV. It is called its
  `CONVERSATION TITLE`, else after the people one message of it is from and
  to. A sender's name stays in the message, since only a connection has a
  card.
- **A post** is the URN in the link on a share or a comment
  (`urn:li:ugcPost:…`), else the link. LinkedIn exports only what the
  account wrote, so a post of someone else's is a note that it is left out,
  dated by the first comment on it. A row with no link is a post of its
  own.
- Everything in `Shares.csv` and `Comments.csv` is the account's, under
  its primary address in `Email Addresses.csv`.
