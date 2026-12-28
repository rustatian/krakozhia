-- Canonicalize repo-backed project slugs to GitHub repository short names,
-- merge duplicate rows sharing one repo_full_name, and enforce uniqueness.

CREATE TEMP TABLE _kb_project_merges (
    old_slug TEXT PRIMARY KEY,
    new_slug TEXT NOT NULL
) ON COMMIT DROP;

WITH repo_rows AS (
    SELECT
        slug,
        parent_slug,
        description,
        created_at,
        lower(repo_full_name) AS repo_key,
        CASE
            WHEN position('/' IN repo_full_name) > 0 THEN lower(split_part(repo_full_name, '/', 2))
            ELSE ''
        END AS short_slug,
        (
            position('/' IN repo_full_name) > 0
            AND lower(split_part(repo_full_name, '/', 2)) ~ '^[a-z0-9][a-z0-9._-]{0,63}$'
            AND lower(split_part(repo_full_name, '/', 2)) NOT LIKE '%..%'
        ) AS short_valid
    FROM kb_projects
    WHERE repo_full_name <> ''
),
short_slug_counts AS (
    SELECT short_slug, COUNT(DISTINCT repo_key) AS repo_count
    FROM repo_rows
    WHERE short_valid
    GROUP BY short_slug
),
fallback_winner AS (
    SELECT DISTINCT ON (repo_key)
        repo_key,
        slug
    FROM repo_rows
    ORDER BY
        repo_key,
        (description <> '') DESC,
        (parent_slug IS NOT NULL) DESC,
        created_at ASC,
        slug ASC
),
resolved_targets AS (
    SELECT
        rr.slug,
        CASE
            WHEN rr.short_valid
                 AND sc.repo_count = 1
                 AND NOT EXISTS (
                     SELECT 1
                     FROM kb_projects occ
                     WHERE occ.slug = rr.short_slug
                       AND lower(occ.repo_full_name) <> rr.repo_key
                 )
            THEN rr.short_slug
            ELSE fw.slug
        END AS target_slug
    FROM repo_rows rr
    LEFT JOIN short_slug_counts sc ON sc.short_slug = rr.short_slug AND rr.short_valid
    JOIN fallback_winner fw ON fw.repo_key = rr.repo_key
)
INSERT INTO _kb_project_merges (old_slug, new_slug)
SELECT slug, target_slug
FROM resolved_targets
WHERE slug <> target_slug;

CREATE TEMP TABLE _kb_project_donors ON COMMIT DROP AS
WITH donor_ranked AS (
    SELECT
        m.new_slug,
        p.slug AS old_slug,
        p.name,
        p.parent_slug,
        p.description,
        p.repo_full_name,
        p.metadata_json,
        p.created_at,
        p.updated_at,
        ROW_NUMBER() OVER (
            PARTITION BY m.new_slug
            ORDER BY
                (p.description <> '') DESC,
                (p.parent_slug IS NOT NULL) DESC,
                p.created_at ASC,
                p.slug ASC
        ) AS prio
    FROM _kb_project_merges m
    JOIN kb_projects p ON p.slug = m.old_slug
),
best_base AS (
    SELECT new_slug, name, repo_full_name
    FROM donor_ranked
    WHERE prio = 1
),
best_name AS (
    SELECT DISTINCT ON (new_slug)
        new_slug,
        name
    FROM donor_ranked
    WHERE description <> '' OR lower(name) <> old_slug
    ORDER BY new_slug, prio ASC
),
best_desc AS (
    SELECT DISTINCT ON (new_slug)
        new_slug,
        description
    FROM donor_ranked
    WHERE description <> ''
    ORDER BY new_slug, prio ASC
),
best_parent AS (
    SELECT DISTINCT ON (dr.new_slug)
        dr.new_slug,
        dr.parent_slug
    FROM donor_ranked dr
    LEFT JOIN _kb_project_merges pm ON pm.old_slug = dr.parent_slug
    WHERE dr.parent_slug IS NOT NULL
      AND COALESCE(pm.new_slug, dr.parent_slug) <> dr.new_slug
    ORDER BY dr.new_slug, dr.prio ASC
),
meta_ranked AS (
    SELECT DISTINCT ON (dr.new_slug, kv.key)
        dr.new_slug,
        kv.key,
        kv.value
    FROM donor_ranked dr
    CROSS JOIN LATERAL jsonb_each(
        CASE
            WHEN jsonb_typeof(dr.metadata_json) = 'object' THEN dr.metadata_json
            ELSE '{}'::jsonb
        END
    ) AS kv(key, value)
    ORDER BY dr.new_slug, kv.key, dr.prio ASC
),
merged_meta AS (
    SELECT
        new_slug,
        jsonb_object_agg(key, value) AS metadata_json
    FROM meta_ranked
    GROUP BY new_slug
),
donor_bounds AS (
    SELECT
        new_slug,
        MIN(created_at) AS created_at,
        MAX(updated_at) AS updated_at
    FROM donor_ranked
    GROUP BY new_slug
)
SELECT
    bb.new_slug,
    COALESCE(bn.name, bb.name) AS name,
    (bn.name IS NOT NULL) AS has_custom_name,
    bp.parent_slug,
    COALESCE(bd.description, '') AS description,
    bb.repo_full_name,
    COALESCE(mm.metadata_json, '{}'::jsonb) AS metadata_json,
    db.created_at,
    db.updated_at
FROM best_base bb
JOIN donor_bounds db ON db.new_slug = bb.new_slug
LEFT JOIN best_name bn ON bn.new_slug = bb.new_slug
LEFT JOIN best_desc bd ON bd.new_slug = bb.new_slug
LEFT JOIN best_parent bp ON bp.new_slug = bb.new_slug
LEFT JOIN merged_meta mm ON mm.new_slug = bb.new_slug;

-- Insert missing canonical rows with NULL parent_slug and merge richer metadata onto existing targets.
MERGE INTO kb_projects AS t
USING _kb_project_donors AS d
ON t.slug = d.new_slug
WHEN MATCHED THEN
    UPDATE SET
        name = CASE
            WHEN t.description = ''
                 AND lower(t.name) = t.slug
                 AND d.has_custom_name
            THEN d.name
            ELSE t.name
        END,
        description = CASE WHEN t.description = '' THEN d.description ELSE t.description END,
        metadata_json = d.metadata_json || t.metadata_json,
        created_at = LEAST(t.created_at, d.created_at),
        updated_at = GREATEST(t.updated_at, d.updated_at)
WHEN NOT MATCHED THEN
    INSERT (
        slug, name, parent_slug, description, repo_full_name, metadata_json, created_at, updated_at
    )
    VALUES (
        d.new_slug, d.name, NULL, d.description, d.repo_full_name, d.metadata_json, d.created_at, d.updated_at
    );

-- Rewrite surviving parent pointers and copy donor parents in one cycle-safe pass.
WITH desired_parents AS (
    SELECT
        p.slug,
        CASE
            WHEN pm.new_slug IS NOT NULL THEN pm.new_slug
            WHEN p.parent_slug IS NULL AND d.parent_slug IS NOT NULL
            THEN COALESCE(dpm.new_slug, d.parent_slug)
            ELSE p.parent_slug
        END AS parent_slug,
        (pm.new_slug IS NOT NULL OR (p.parent_slug IS NULL AND d.parent_slug IS NOT NULL)) AS changed
    FROM kb_projects p
    LEFT JOIN _kb_project_merges pm ON pm.old_slug = p.parent_slug
    LEFT JOIN _kb_project_donors d ON d.new_slug = p.slug
    LEFT JOIN _kb_project_merges dpm ON dpm.old_slug = d.parent_slug
    WHERE NOT EXISTS (SELECT 1 FROM _kb_project_merges om WHERE om.old_slug = p.slug)
),
resolved_parents AS (
    SELECT
        dp.slug,
        CASE
            WHEN dp.parent_slug IS NOT NULL
                 AND dp.parent_slug <> dp.slug
                 AND NOT EXISTS (
                     WITH RECURSIVE ancestors AS (
                         SELECT a.slug, a.parent_slug, ARRAY[a.slug] AS path
                         FROM desired_parents a
                         WHERE a.slug = dp.parent_slug
                         UNION ALL
                         SELECT a.slug, a.parent_slug, anc.path || a.slug
                         FROM desired_parents a
                         JOIN ancestors anc ON a.slug = anc.parent_slug
                         WHERE NOT a.slug = ANY(anc.path)
                     )
                     SELECT 1 FROM ancestors WHERE slug = dp.slug
                 )
            THEN dp.parent_slug
            ELSE NULL
        END AS parent_slug
    FROM desired_parents dp
    WHERE dp.changed
    UNION ALL
    SELECT old_slug AS slug, NULL::TEXT AS parent_slug
    FROM _kb_project_merges
)
UPDATE kb_projects p
SET parent_slug = rp.parent_slug
FROM resolved_parents rp
WHERE p.slug = rp.slug;

-- Keep the newest row when merged projects share the same non-empty source_ref.
WITH ranked AS (
    SELECT
        d.id,
        ROW_NUMBER() OVER (
            PARTITION BY COALESCE(m.new_slug, d.project_slug), d.source_ref
            ORDER BY d.updated_at DESC, d.created_at DESC, d.id DESC
        ) AS rn
    FROM kb_documents d
    LEFT JOIN _kb_project_merges m ON m.old_slug = d.project_slug
    LEFT JOIN _kb_project_donors t ON t.new_slug = d.project_slug
    WHERE d.source_ref <> ''
      AND (m.old_slug IS NOT NULL OR t.new_slug IS NOT NULL)
)
DELETE FROM kb_documents
WHERE id IN (SELECT id FROM ranked WHERE rn > 1);

UPDATE kb_documents d
SET project_slug = m.new_slug
FROM _kb_project_merges m
WHERE d.project_slug = m.old_slug;

UPDATE kb_benchmarks b
SET project_slug = m.new_slug
FROM _kb_project_merges m
WHERE b.project_slug = m.old_slug;

UPDATE kb_reviews r
SET project_slug = m.new_slug
FROM _kb_project_merges m
WHERE r.project_slug = m.old_slug;

DELETE FROM kb_projects p
USING _kb_project_merges m
WHERE p.slug = m.old_slug;

CREATE UNIQUE INDEX IF NOT EXISTS kb_projects_repo_full_name_uidx
    ON kb_projects (lower(repo_full_name))
    WHERE repo_full_name <> '';
