# Perseus: what becomes what

The raw store holds each TEI file whole, by its name
(`perseus_files`, its bytes in the blob store). Only Thucydides'
*Histories* is read: a file is an edition of it when its name is
`tlg0003.tlg001.<edition>.xml`.

## Functions

[`organize.rs`](src/organize.rs) is eight functions, run by
[`etl/organize`](/datalib/backend/etl/organize/README.md). The first three
fill tables:

| function | once for each | reads besides | fills |
|---|---|---|---|
| `titles` | file, of which `__cts__.xml` says something | its bytes | `organize_titles`: what each edition is called |
| `passages` | file, of which an edition says something | its bytes | `organize_passages`: the text of each section |
| `aligned` | passage of the first edition of a pair | the same passage in the second | `organize_aligned`: which sentences go together |

and the rest make nodes:

| function | once for each | reads besides | its node |
|---|---|---|---|
| `work` | source | whether any file is an edition | `Work` |
| `edition` | file | its title | `Edition`, in the work |
| `book` | book number | | `Book`, a page with a title alone, in the work |
| `section` | passage | its rows of `organize_aligned`, for each pair it is in | `Section`, in its chapter; in an edition that is in a pair, a `Sentence` for each of its own, with an edge to those it goes with |
| `chapter` | chapter of an edition | the edition's title, its passages, whether the paired edition has the chapter | `Chapter`, in its edition: a page the sections are read in, with an edge to the same chapter of each edition paired with it |

A file that is not well-formed XML, or not UTF-8, is a problem that names
it, and the nodes made of it before stay.

## What is text

- A section is a `<div subtype="section">` in a chapter in a book, inside
  `<body>`. A chapter with none is its section 1. The text is all that is
  inside, notes included, with each run of white space one space.
- A book, chapter or section whose number is not a whole number is left
  out: they are an editor's front and back matter.
- A title is the `<label>` in `__cts__.xml` and the surname its
  `<description>` puts before `translator` or `editor`. An edition it does
  not name is called by the last part of its id (`grc2`).

## Alignment

`alignment_pairs` in the step's params is a list of pairs of editions.
Each pair is aligned once, whichever way round it is written
([`render/align`](src/render/align/mod.rs)): both texts are split into
sentences, each sentence is embedded, and the best run of groups is found.
The model is read the first time a section needs it, and a section of one
sentence in each edition does not.

In an edition that is in a pair every sentence is a node, and a `<span>`
with its uuid in the section's text, so that one leads to its like.

## Dates

The nodes have no date upstream. `created_at` is made up, a second for a
chapter and a millisecond for a section, so that a list by date is in
reading order.
