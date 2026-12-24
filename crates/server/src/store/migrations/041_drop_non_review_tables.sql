ALTER TABLE reviews
    ADD COLUMN IF NOT EXISTS design_doc_md TEXT NOT NULL DEFAULT '';

ALTER TABLE reviews
    DROP COLUMN IF EXISTS design_doc_id;

DROP INDEX IF EXISTS reviews_design_doc_idx;

DROP TABLE IF EXISTS
    review_why_notes,
    tutorial_comments,
    tutorial_notes,
    tutorial_files,
    tutorial_steps,
    tutorials,
    github_check_runs,
    github_comments,
    github_webhook_deliveries,
    github_items,
    github_milestones,
    github_repos,
    github_installations,
    project_repos,
    chat_sessions,
    benchmarks,
    chunks,
    document_revisions,
    documents,
    notes,
    record_links,
    enrichment_jobs,
    global_instructions,
    learnings,
    resources,
    project_briefs,
    project_aliases;
