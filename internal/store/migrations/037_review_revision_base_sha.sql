ALTER TABLE review_revisions
    ADD COLUMN IF NOT EXISTS base_sha TEXT NOT NULL DEFAULT '';

UPDATE review_revisions AS rr
SET base_sha = r.base_sha
FROM reviews AS r
WHERE rr.review_id = r.id
  AND rr.revision = 1
  AND rr.base_sha = ''
  AND r.base_sha <> ''
  AND NOT EXISTS (
      SELECT 1
      FROM review_revisions AS rr2
      WHERE rr2.review_id = rr.review_id
        AND rr2.revision > 1
  );
