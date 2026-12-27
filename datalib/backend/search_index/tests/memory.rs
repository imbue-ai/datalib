//! What reading the index holds at its peak, against what it keeps. One
//! test, in a program of its own: the count is of the whole process.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use datalib_search_index::{
    chunk::four_bytes_a_token, model_key, ChunkedDoc, Index, IndexDoc, IndexSection,
    InferenceCache, Reader,
};

/// Bytes our own code has allocated and not freed, and the most there were.
/// SQLite's C allocations are not in it.
struct Counting;
static NOW: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let now = NOW.fetch_add(layout.size(), Relaxed) + layout.size();
        PEAK.fetch_max(now, Relaxed);
        System.alloc(layout)
    }
    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        NOW.fetch_sub(layout.size(), Relaxed);
        System.dealloc(at, layout)
    }
}

#[global_allocator]
static COUNTING: Counting = Counting;

/// A chat with several messages, whose uuids are as long as real ones.
fn chat(n: usize) -> IndexDoc {
    let uuid = |piece: usize| format!("{n:08x}-0000-8000-8000-{piece:012x}");
    IndexDoc {
        source_id: "chat".into(),
        document_uuid: uuid(0),
        key: datalib_search_index::IndexKey::drawn_now(format!("hash-{n}")),
        title: "Ten Forward".into(),
        head: None,
        context: String::new(),
        sections: (1..=PIECES)
            .map(|piece| IndexSection {
                order_key: format!("2364-01-01T00:00:00.{piece:06}+00:00"),
                parts: Vec::new(),
                uuid: Some(uuid(piece)),
                text: format!("report {piece} from deck {n}\n"),
                lead: None,
            })
            .collect(),
    }
}

const PIECES: usize = 8;
/// Many times what is read together.
const CHATS: usize = 10_000;

/// The search applet reads the index whole after every sync, and holds the
/// reading before it meanwhile. It read every row as text before building
/// what it keeps: over 1 GB, to keep 180 MB, of a library of 230,000
/// documents.
#[tokio::test]
async fn reading_the_index_holds_little_more_than_what_it_keeps() {
    let dir = tempfile::tempdir().unwrap();
    let (index_at, cache_at) = (
        dir.path().join("index.sqlite"),
        dir.path().join("cache.sqlite"),
    );
    let index = Index::open(&index_at).await.unwrap();
    let cache = InferenceCache::open(&cache_at).await.unwrap();
    for from in (0..CHATS).step_by(1_000) {
        let docs: Vec<IndexDoc> = (from..from + 1_000).map(chat).collect();
        index.put(&docs).await.unwrap();
        let cut: Vec<ChunkedDoc> = docs
            .iter()
            .map(|d| ChunkedDoc::cut(d, &four_bytes_a_token).unwrap())
            .collect();
        cache.file_chunks(&model_key(), &cut).await.unwrap();
        // Only a document with a vector is kept.
        let vectors: Vec<(String, Vec<f32>)> = docs
            .iter()
            .flat_map(|d| d.prompted(&four_bytes_a_token).unwrap())
            .map(|chunk| (chunk.hash, vec![0.6, 0.8]))
            .collect();
        cache.put(&model_key(), &vectors).await.unwrap();
    }
    index.close().await;
    cache.close().await;
    let reader = Reader::open(&index_at, &cache_at).await.unwrap().unwrap();

    let before = NOW.load(Relaxed);
    PEAK.store(before, Relaxed);
    let held = reader.held(&model_key()).await.unwrap();
    let kept = NOW.load(Relaxed) - before;
    let peak = PEAK.load(Relaxed) - before;
    assert_eq!(held.docs.len(), CHATS);
    assert!(held.docs.values().all(|d| d.pieces.len() == PIECES));
    reader.close().await;

    assert!(
        peak < 2 * kept,
        "{} kB at the peak, to keep {} kB",
        peak >> 10,
        kept >> 10
    );
}
