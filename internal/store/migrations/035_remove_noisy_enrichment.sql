-- Remove retired LLM-generated project briefs, roadmap docs, distilled chat docs, and chunk context prefixes.
DROP TABLE IF EXISTS project_briefs;

ALTER TABLE chat_sessions
    DROP COLUMN IF EXISTS document_id,
    DROP COLUMN IF EXISTS distilled_hash;

UPDATE chat_sessions
SET raw_excerpt = ''
WHERE raw_excerpt <> '' AND learnings_hash <> '' AND learnings_hash = transcript_hash;

DELETE FROM documents
WHERE doc_type = 'chat'
   OR (doc_type = 'roadmap' AND source_agent = 'githubsync' AND name IN ('roadmap', 'org-roadmap'));

DELETE FROM record_links
WHERE (source_kind = 'doc' AND NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = record_links.source_id))
   OR (target_kind = 'doc' AND NOT EXISTS (SELECT 1 FROM documents d WHERE d.id = record_links.target_id));

UPDATE chunks
SET context_prefix = ''
WHERE context_prefix <> '';

DELETE FROM enrichment_jobs
WHERE job_type IN ('distill_chat', 'distill_org_roadmap', 'distill_project_roadmap', 'refresh_brief');
