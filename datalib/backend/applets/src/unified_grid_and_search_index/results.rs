//! The ordered results of recent searches. A search's rows are listed once
//! per query, sort and commit, then every page of it is a slice of the
//! list: the second page of a search does not run it again.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use datalib_unified_grid_and_search_index::group::Within;
use datalib_unified_grid_and_search_index::hits::index_state::IndexStamp;
use datalib_unified_grid_and_search_index::hits::{Landed, Quote};
use datalib_unified_grid_and_search_index::search::QuotedAt;
use datalib_unified_grid_and_search_index::sort::Sort;

/// Searches kept.
const CAPACITY: usize = 16;

/// The most rows the kept searches hold between them. A row is about 100
/// bytes and one that words found about 300, and a common word finds a
/// hundred thousand.
const ROWS_HELD: usize = 2_000_000;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Key {
    pub q: String,
    pub sort: Vec<Sort>,
    /// The group whose rows these are; empty for the whole search.
    pub within: Vec<Within>,
    /// The commit the list was read at, `None` before the index has one.
    /// A search after the index moves is a different key, so a list never
    /// outlives the rows it names.
    pub at: Option<String>,
    /// For a search by free text, the inference cache's file as it was:
    /// an `embed` or `embed_images` that files new vectors moves it and
    /// not the index, and a list ranked before must not outlive them.
    pub vectors: Option<IndexStamp>,
}

/// One row of a search's result, in order.
#[derive(Debug, Clone)]
pub struct Entry {
    pub uuid: String,
    /// What free text found there; `None` for a search with none. Shared by
    /// every list the row is in, so each quotes it once.
    pub hit: Option<Arc<Hit>>,
}

/// What free text found in a document, landed on one of its rows.
#[derive(Debug)]
pub struct Hit {
    pub document: String,
    pub score: f64,
    /// What to quote, and the lines quoted from it, read the first time a
    /// page shows the row.
    pub quote: Quote,
    pub quoted: OnceLock<Quoted>,
}

/// What a row shows of what matched, and where that is when it is from
/// further into the row than its opening words. Boxed, since every hit a
/// search finds has room for one and only a page's hits are quoted.
#[derive(Debug, Default)]
pub struct Quoted {
    pub words: String,
    pub at: Option<Box<QuotedAt>>,
}

impl Entry {
    pub fn listed(uuid: String) -> Self {
        Self { uuid, hit: None }
    }

    pub fn found(document: String, score: f64, landed: Landed) -> Self {
        Self {
            uuid: landed.row,
            hit: Some(Arc::new(Hit {
                document,
                score,
                quote: landed.quote,
                quoted: OnceLock::new(),
            })),
        }
    }

    /// The document free text found, or the row itself.
    pub fn document(&self) -> &str {
        self.hit.as_ref().map_or(&self.uuid, |h| &h.document)
    }

    /// Whether `uuid` is this row, or the document found at it.
    fn names(&self, uuid: &str) -> bool {
        self.uuid == uuid || self.document() == uuid
    }
}

#[derive(Default)]
pub struct ResultCache {
    lists: Mutex<VecDeque<(Key, Arc<Vec<Entry>>)>>,
    turns: Mutex<HashMap<Key, Arc<tokio::sync::Mutex<()>>>>,
}

impl ResultCache {
    /// Held while one request lists `key`. A search card asks for a
    /// query's rows and its groups at once, and ranking one can take
    /// seconds: without a turn, both miss the cache and the same words are
    /// ranked twice, the second waiting behind the first.
    /// Look in the cache again once the turn is yours.
    pub async fn turn(&self, key: &Key) -> tokio::sync::OwnedMutexGuard<()> {
        let gate = {
            let mut turns = self.turns.lock().unwrap_or_else(|e| e.into_inner());
            // A gate only the map holds is one nobody is waiting on.
            turns.retain(|_, g| Arc::strong_count(g) > 1);
            turns.entry(key.clone()).or_default().clone()
        };
        gate.lock_owned().await
    }

    pub fn get(&self, key: &Key) -> Option<Arc<Vec<Entry>>> {
        let mut entries = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        let i = entries.iter().position(|(k, _)| k == key)?;
        let found = entries.remove(i)?;
        let list = found.1.clone();
        entries.push_front(found);
        Some(list)
    }

    pub fn put(&self, key: Key, list: Arc<Vec<Entry>>) {
        let mut entries = self.lists.lock().unwrap_or_else(|e| e.into_inner());
        entries.retain(|(k, _)| k != &key);
        entries.push_front((key, list));
        entries.truncate(CAPACITY);
        let mut rows = 0;
        let fit = entries
            .iter()
            .take_while(|(_, list)| {
                rows += list.len();
                rows <= ROWS_HELD
            })
            .count();
        // The newest stays, however long, for its next page.
        entries.truncate(fit.max(1));
    }
}

/// What a search's filters keep, worked out once per query and commit and
/// shared by every answer to it: Words and Meaning rank only what it keeps,
/// a page lands only on its rows.
/// Asked of the index each time, one person key cost seconds per ask, and
/// one search asked four or five times.
pub type Keyed = datalib_search_index::KeptDocuments;

/// A search's terms, written out, and the commit they were read at.
pub type KeyedKey = (String, Option<String>);

/// The terms of the last few searches, as `Keyed`: a search card asks for
/// its Best, Words and Meaning answers with the same keys.
#[derive(Default)]
pub struct KeyedCache {
    entries: VecDeque<(KeyedKey, Arc<Keyed>)>,
}

impl KeyedCache {
    pub fn get(&mut self, key: &KeyedKey) -> Option<Arc<Keyed>> {
        let i = self.entries.iter().position(|(k, _)| k == key)?;
        let found = self.entries.remove(i)?;
        let keyed = found.1.clone();
        self.entries.push_front(found);
        Some(keyed)
    }

    pub fn put(&mut self, key: KeyedKey, keyed: Arc<Keyed>) {
        self.entries.retain(|(k, _)| k != &key);
        self.entries.push_front((key, keyed));
        self.entries.truncate(KEYED_CAPACITY);
    }
}

/// A key that keeps nearly every row holds a set of nearly a million
/// uuids, so only a few are kept.
const KEYED_CAPACITY: usize = 4;

/// The most rows one page carries.
pub const MAX_PAGE: usize = 100_000;

/// A page's size once it also reaches the row `through` names, wherever
/// that row is past `offset`: a grid re-reading the rows it holds, or
/// seeking a selected row, asks for them in one request.
pub fn reaching(list: &[Entry], offset: usize, limit: usize, through: Option<&str>) -> usize {
    let target = through.and_then(|uuid| list.iter().position(|e| e.names(uuid)));
    let needed = target.map_or(0, |i| (i + 1).saturating_sub(offset));
    limit.max(needed).min(MAX_PAGE)
}

/// Which of `ids` are among the search's rows, in the order asked: how a
/// grid learns whether a selected row it has not loaded is still in the
/// results of a new search.
pub fn among(list: &[Entry], ids: &[String]) -> Vec<String> {
    let held: std::collections::HashSet<&str> = list
        .iter()
        .flat_map(|e| [e.uuid.as_str(), e.document()])
        .collect();
    ids.iter()
        .filter(|id| held.contains(id.as_str()))
        .cloned()
        .collect()
}

/// The `limit` entries from `offset`, and the offset of the next page, or
/// `None` when these reach the end.
pub fn page(list: &[Entry], offset: usize, limit: usize) -> (&[Entry], Option<usize>) {
    let start = offset.min(list.len());
    let end = start.saturating_add(limit).min(list.len());
    let next = (end < list.len()).then_some(end);
    (&list[start..end], next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(n: usize) -> Vec<Entry> {
        (0..n).map(|i| Entry::listed(format!("u{i}"))).collect()
    }

    fn key(q: &str, at: &str) -> Key {
        Key {
            q: q.into(),
            sort: Vec::new(),
            within: Vec::new(),
            at: Some(at.into()),
            vectors: None,
        }
    }

    #[test]
    fn pages_cover_the_list_once_and_say_where_the_next_starts() {
        let l = list(5);
        let (first, next) = page(&l, 0, 2);
        assert_eq!(first.len(), 2);
        assert_eq!(next, Some(2));
        let (last, next) = page(&l, 4, 2);
        assert_eq!(last[0].uuid, "u4");
        assert_eq!(next, None, "the last page says there is no more");
        let (exact, next) = page(&l, 3, 2);
        assert_eq!(exact.len(), 2);
        assert_eq!(next, None, "a page ending on the last row is the last");
    }

    #[test]
    fn among_answers_which_ids_the_search_holds_in_the_order_asked() {
        let ids = ["u7", "gone", "u2"].map(String::from);
        assert_eq!(among(&list(10), &ids), ["u7", "u2"]);
        assert!(among(&list(10), &[]).is_empty());
    }

    #[test]
    fn a_page_stretches_to_reach_the_row_it_is_asked_through() {
        let l = list(10);
        assert_eq!(reaching(&l, 0, 2, Some("u6")), 7);
        assert_eq!(reaching(&l, 4, 2, Some("u6")), 3, "counted from the offset");
        assert_eq!(
            reaching(&l, 0, 5, Some("u1")),
            5,
            "never shorter than asked"
        );
        assert_eq!(reaching(&l, 8, 2, Some("u1")), 2, "a row already passed");
        assert_eq!(reaching(&l, 0, 2, Some("gone")), 2, "a row the list lacks");
        assert_eq!(reaching(&l, 0, 2, None), 2);
        assert_eq!(reaching(&l, 0, MAX_PAGE + 1, None), MAX_PAGE);
    }

    /// An offset past the end is an empty last page, not a panic: the list
    /// may have been rebuilt shorter since the client counted.
    #[test]
    fn an_offset_past_the_end_is_an_empty_last_page() {
        let l = list(3);
        let (rows, next) = page(&l, 10, 5);
        assert!(rows.is_empty());
        assert_eq!(next, None);
    }

    #[test]
    fn a_list_is_found_again_only_under_its_own_key() {
        let cache = ResultCache::default();
        cache.put(key("a", "c1"), Arc::new(list(2)));
        assert_eq!(cache.get(&key("a", "c1")).map(|l| l.len()), Some(2));
        assert!(
            cache.get(&key("a", "c2")).is_none(),
            "the index moved: a new commit is a new list"
        );
        assert!(cache.get(&key("b", "c1")).is_none());
    }

    /// The least recently used list goes first, so the searches a person
    /// is paging through stay while ones left behind make room.
    #[test]
    fn it_keeps_the_most_recently_used_lists() {
        let cache = ResultCache::default();
        for i in 0..CAPACITY {
            cache.put(key(&format!("q{i}"), "c"), Arc::new(list(1)));
        }
        assert!(cache.get(&key("q0", "c")).is_some());
        cache.put(key("new", "c"), Arc::new(list(1)));
        assert!(cache.get(&key("q0", "c")).is_some(), "just used, so kept");
        assert!(
            cache.get(&key("q1", "c")).is_none(),
            "least recently used, so gone"
        );
    }

    #[test]
    fn long_lists_make_room_for_each_other_but_the_newest_stays() {
        let cache = ResultCache::default();
        let long = Arc::new(list(ROWS_HELD / 2));
        for q in ["a", "b", "c"] {
            cache.put(key(q, "c"), long.clone());
        }
        assert!(cache.get(&key("a", "c")).is_none());
        assert!(cache.get(&key("b", "c")).is_some());
        assert!(cache.get(&key("c", "c")).is_some());
        cache.put(key("longest", "c"), Arc::new(list(ROWS_HELD + 1)));
        assert!(cache.get(&key("longest", "c")).is_some());
        assert!(cache.get(&key("c", "c")).is_none());
    }

    /// The search card's rows and groups arrive together for one query;
    /// the second must wait for the first's list rather than rank the
    /// words again.
    #[tokio::test]
    async fn a_second_ask_waits_for_the_list_being_made() {
        let cache = Arc::new(ResultCache::default());
        let k = key("warp core", "c1");
        let first = cache.turn(&k).await;

        let ranked_again = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let second = tokio::spawn({
            let (cache, k, ranked_again) = (cache.clone(), k.clone(), ranked_again.clone());
            async move {
                let _turn = cache.turn(&k).await;
                if cache.get(&k).is_none() {
                    ranked_again.store(true, std::sync::atomic::Ordering::SeqCst);
                }
            }
        });
        // On the test's one thread, this is where the second ask runs up
        // to its turn.
        tokio::task::yield_now().await;
        cache.put(k.clone(), Arc::new(list(3)));
        drop(first);
        second.await.unwrap();
        assert!(
            !ranked_again.load(std::sync::atomic::Ordering::SeqCst),
            "the second ask found the first one's list"
        );
    }

    #[tokio::test]
    async fn different_searches_do_not_wait_on_each_other() {
        let cache = ResultCache::default();
        let _a = cache.turn(&key("a", "c1")).await;
        let _b = cache.turn(&key("b", "c1")).await;
        let _a_later = cache.turn(&key("a", "c2")).await;
    }
}
