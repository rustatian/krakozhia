CREATE INDEX IF NOT EXISTS chunks_embedding_hnsw_idx
    ON chunks USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;

CREATE INDEX IF NOT EXISTS notes_embedding_hnsw_idx
    ON notes USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;

CREATE INDEX IF NOT EXISTS github_items_embedding_hnsw_idx
    ON github_items USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;

CREATE INDEX IF NOT EXISTS learnings_embedding_hnsw_idx
    ON learnings USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;

CREATE INDEX IF NOT EXISTS resources_embedding_hnsw_idx
    ON resources USING hnsw (embedding vector_cosine_ops)
    WHERE embedding IS NOT NULL;
