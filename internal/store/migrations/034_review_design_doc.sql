ALTER TABLE reviews
    ADD COLUMN IF NOT EXISTS design_doc_id TEXT REFERENCES documents(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS reviews_design_doc_idx
    ON reviews (design_doc_id)
    WHERE design_doc_id IS NOT NULL;
