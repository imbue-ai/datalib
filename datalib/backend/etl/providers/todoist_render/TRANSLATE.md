# Todoist: what becomes what

One document per project. Its sections, its tasks and every comment are
each a node of their own, built from one row of the raw store
([`../todoist/INGEST.md`](../todoist/INGEST.md)).

## Functions

[`organize.rs`](src/organize.rs) lists them, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md):

| function | once for each | makes |
|---|---|---|
| `person` | row of `user` and `collaborators` | their row of `organize_people`: an address, else a name |
| `place` | task | its row of `organize_tasks`: its project, section, parent and order |
| `section` | row of `sections` | the section's heading |
| `task` | task | the task |
| `completed` | section with completed tasks, and project with some in no section | what they are folded under |
| `comment` | row of `notes` | the comment, in its task |
| `project_comment` | row of `project_notes` | the comment |
| `project_comments` | project with comments | the heading over them |
| `project` | row of `projects`, and project only a task or another project names | the document's own node |
| `people`, `card` | source, and address | the `People` place, and a card in it |

A task's place on the page is its section's order, then its own under
each open task above it, so `task` and `comment` walk up `organize_tasks`
by id and read no other task.

## The page

- **The project**: its name, linking to
  `https://app.todoist.com/app/project/<id>`, whether it is archived, and
  its description. Then its own comments, under "Comments on the project".
- **Tasks in no section**, then **each section** in `section_order`, a
  `##` heading. A task whose section was deleted is in none.
- **Open tasks** as a tree: a task, its comments, then its subtasks one
  heading level down (`###`, to `######`), siblings in `child_order`. A
  task whose parent is completed, deleted or in another section is a
  top-level one. Each is `☐` and its text, then one line: its priority as
  the app shows it (the API's 4 is `p1`), its due date (and the words of a
  recurring one), its deadline and duration, its labels as `@name`, and
  who it is assigned to; then its description.
- **Completed tasks** of each section, newest first, each with its
  comments, folded under "✓ Completed".
- A **comment** has the header every renderer uses. A file on it is a link
  to Todoist's URL for it.

Task text, descriptions and comments are Todoist markdown and go in as
written, HTML included; each is a section of its own
([`chat-common/README.md`](../../chat-common/README.md#plain-text-is-escaped-the-ui-sanitizes-the-rest)).
A project's and a section's names are plain text and escaped as such.

### Which record says what about a task

A task can be in `items` (from `/sync`), in `completed_items` (from the
completed-tasks endpoint), or both. The `items` row wins: it is the more
recent, and it says when a completed task was opened again (`checked:
false`). A task is completed when that row says `checked`, or when only the
completed list has it. One whose winning row says `is_deleted` is left out.

### A project the store does not hold

The completed list can name a project the sync never sent: an archived
one, whose row a full sync leaves out. Its tasks get a document titled
`Project <id>` that says so. A project Todoist deleted has no document; it
is a bare place while a project that is one sits under it.

## Nodes

| kind | one per | `created_at` | `modified_at` | `item_count` |
|---|---|---|---|---|
| Todoist Project | project; its document | the earliest stamp in the document | the latest | its tasks and comments |
| Todoist Section | section | — | — | — |
| Todoist Task | task, open or completed | `added_at` | `updated_at`, when it differs from `added_at` | 1 |
| Todoist Comment | comment on a task or a project | `posted_at` | — | 1 |
| Part | "Comments on the project"; "Completed", for each section | — | — | — |
| Contact | address of the account or a collaborator | — | — | — |

A task's author is whoever added it (`added_by_uid`, else `user_id`), a
comment's is `posted_uid`: by their address, whose card has their name. One
with no address is named, and one no row describes is "Todoist user <id>".
The account's own card says it is the account's. Its address is each
section's `upstream_account`.

A project sits in the project above it (`parent_id`). A task sits in its
parent task where Todoist names one in the project, else in its section,
else in the project; a comment sits in its task. Sections and tasks sort
among their siblings by Todoist's order, not by time.

Ids (`src/ids.rs`): a project by its id with no stamp, so that a download
problem naming the project finds its document; a task by its id and
`added_at`; a comment by its id and `posted_at`, task and project comments
as two kinds; a card by its address.

## Not verified against the live API

None of these was seen on a real account:

- that a completed task in `/sync`'s `items` keeps its `project_id` and
  `section_id`;
- the project URL form `app.todoist.com/app/project/<id>` (only the task
  form is in the reference);
- that `posted_uid` on a project comment is sometimes a number, as the
  reference's table says; both are read.
