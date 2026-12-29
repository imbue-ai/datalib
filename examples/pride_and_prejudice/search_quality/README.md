# How well search finds things in Elizabeth's library

[`questions.toml`](questions.toml) holds what Elizabeth might type to find
something, and the thing she means. Each question is asked of the shipped
search, and scored by where its answer came in the list.

```sh
bazelisk run //examples/pride_and_prejudice/search_quality:measure -- --out before.json
```

prints the share of questions answered in the first 1, 3 and 10 results, by
how they were asked and by source, in about half a minute.
Every flag of [`scripts/search_eval.py run`](../../../scripts/search_eval.py)
works after the `--`, and that script reads the file it writes:

```sh
uv run python scripts/search_eval.py compare before.json after.json   # what moved
uv run python scripts/search_eval.py show after.json --missed on      # what a miss found instead
```

`:search_quality_test` runs with every other test. It fails when:

- a question names something the library no longer holds;
- search finds much less than it did in the first 1, 3 or 10 results;
- the database does over 5% more work for a question, on average, or 25%
  more for the costliest one.

A rank or two either way does not fail it, so measure before and after a
change to search. Its limits are at the top of
[`search_quality_test.py`](search_quality_test.py). Where a change is worth the
work it adds, raise the limit in the same change and say why.

It counts the database's steps and the rows it read, not time, which a busy
machine changes. So it can't see a slower embedding model, or a search that is
slow only over a big library.

This library is small and made up. A change that helps here still has to be
measured on a real one ([`search.md`](../../../docs/dev/search.md)
§"Measuring"), whose questions are private.

## Adding a question

- **Write it from the story, before you search for it.** A question changed
  until it finds its answer measures nothing. For the same reason, leave in
  the ones search gets wrong.
- **Name the answer** (`is`) by its `source` and either its whole `name` or
  some words it `says` in its first 240 characters, with its `kind` where
  that is more than one thing.
- **List whatever else would do** in `also`: a photograph of the moment, the
  walk's GPX file, the novel where it tells the same scene.
- **Give a long document's answer a `passage`**, a few words copied from it.
  A chapter runs to thousands of words, so it counts only when the words
  shown in the result come from within about a screen of the passage. The
  right chapter at the wrong scene is a miss.

| asked as | what it is |
|---|---|
| `words` | a few words she remembers from it |
| `paraphrase` | what it was about, in other words, so it mostly takes search by meaning to find it |
| `keys` | narrowed by who, when or where, or with the novel left out by `-source:novel` ([`searching.md`](../../../docs/user/searching.md)) |

A message in a chat counts as found when the hit is at most two
messages away, since it is then on screen. An email or a letter counts
wherever in it the words shown come from.
