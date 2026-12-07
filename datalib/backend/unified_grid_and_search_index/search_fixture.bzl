"""What a rust_test linking `//datalib/backend/unified_grid_and_search_index:search_fixture` needs.

The fixture's rendered tree, its grid index with the search index's tables,
its vectors and the embedding model, as `data`; and their runfile paths as
`env`.
"""

SEARCH_FIXTURE_DATA = [
    "//tests/fixtures:ingested/backend_index.sqlite",
    "//tests/fixtures:ingested/rendered.tar",
    "//tests/fixtures:ingested/search_index.sqlite",
    "//tests/fixtures:ingested/inference_cache.sqlite",
    "//tests/fixtures:ingested/vectors.embeddinggemma-300M-Q8_0.7a3d42ec.1.f16",
    "//third-party/embedding_models:embeddinggemma",
]

SEARCH_FIXTURE_ENV = {
    "SEARCH_FIXTURE_EMBED_MODEL_RLOC": "$(rlocationpath //third-party/embedding_models:embeddinggemma)",
    "SEARCH_FIXTURE_PLAIN_GRID_RLOC": "$(rlocationpath //tests/fixtures:ingested/backend_index.sqlite)",
    "SEARCH_FIXTURE_GRID_RLOC": "$(rlocationpath //tests/fixtures:ingested/search_index.sqlite)",
    "SEARCH_FIXTURE_RENDERED_RLOC": "$(rlocationpath //tests/fixtures:ingested/rendered.tar)",
    "SEARCH_FIXTURE_VECTORS_RLOC": "$(rlocationpath //tests/fixtures:ingested/inference_cache.sqlite)",
}
