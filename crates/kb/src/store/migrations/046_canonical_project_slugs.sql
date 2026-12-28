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
SELECT DISTINCT ON (m.new_slug)
    m.new_slug,
    p.slug AS old_slug,
    p.name,
    p.parent_slug,
    p.description,
    p.repo_full_name,
    p.metadata_json,
    p.created_at,
    p.updated_at
FROM _kb_project_merges m
JOIN kb_projects p ON p.slug = m.old_slug
ORDER BY
    m.new_slug,
    (p.description <> '') DESC,
    (p.parent_slug IS NOT NULL) DESC,
    p.created_at ASC,
    p.slug ASC;

-- Insert missing canonical rows with NULL parent_slug to avoid FK ordering failures.
INSERT INTO kb_projects (
    slug, name, parent_slug, description, repo_full_name, metadata_json, created_at, updated_at
)
SELECT
    d.new_slug,
    d.name,
    NULL,
    d.description,
    d.repo_full_name,
    d.metadata_json,
    d.created_at,
    d.updated_at
FROM _kb_project_donors d
WHERE NOT EXISTS (
    SELECT 1 FROM kb_projects t WHERE t.slug = d.new_slug
);

-- Copy richer donor metadata onto target rows that already exist.
UPDATE kb_projects t
SET
    name = CASE
        WHEN t.description = ''
             AND lower(t.name) = t.slug
             AND (d.description <> '' OR lower(d.name) <> d.old_slug)
        THEN d.name
        ELSE t.name
    END,
    description = CASE WHEN t.description = '' THEN d.description ELSE t.description END,
    metadata_json = d.metadata_json || t.metadata_json,
    created_at = LEAST(t.created_at, d.created_at),
    updated_at = GREATEST(t.updated_at, d.updated_at)
FROM _kb_project_donors d
WHERE t.slug = d.new_slug;

-- Rewrite existing parent pointers that reference renamed slugs without introducing cycles.
UPDATE kb_projects p
SET parent_slug = CASE
    WHEN m.new_slug <> p.slug
         AND NOT EXISTS (
             WITH RECURSIVE ancestors AS (
                 SELECT
                     ap.slug,
                     COALESCE(am.new_slug, ap.parent_slug) AS parent_slug,
                     ARRAY[ap.slug] AS path
                 FROM kb_projects ap
                 LEFT JOIN _kb_project_merges am ON am.old_slug = ap.parent_slug
                 WHERE ap.slug = m.new_slug
                 UNION ALL
                 SELECT
                     ap.slug,
                     COALESCE(am.new_slug, ap.parent_slug) AS parent_slug,
                     a.path || ap.slug
                 FROM kb_projects ap
                 JOIN ancestors a ON ap.slug = a.parent_slug
                 LEFT JOIN _kb_project_merges am ON am.old_slug = ap.parent_slug
                 WHERE NOT ap.slug = ANY(a.path)
             )
             SELECT 1 FROM ancestors WHERE slug = p.slug
         )
    THEN m.new_slug
    ELSE NULL
END
FROM _kb_project_merges m
WHERE p.parent_slug = m.old_slug;

-- Copy donor parent_slug onto target rows that still have no parent.
UPDATE kb_projects t
SET parent_slug = COALESCE(pm.new_slug, d.parent_slug)
FROM _kb_project_donors d
LEFT JOIN _kb_project_merges pm ON pm.old_slug = d.parent_slug
WHERE t.slug = d.new_slug
  AND t.parent_slug IS NULL
  AND d.parent_slug IS NOT NULL
  AND COALESCE(pm.new_slug, d.parent_slug) <> t.slug
  AND NOT EXISTS (
      WITH RECURSIVE ancestors AS (
          SELECT slug, parent_slug, ARRAY[slug] AS path
          FROM kb_projects
          WHERE slug = COALESCE(pm.new_slug, d.parent_slug)
          UNION ALL
          SELECT p.slug, p.parent_slug, a.path || p.slug
          FROM kb_projects p
          JOIN ancestors a ON p.slug = a.parent_slug
          WHERE NOT p.slug = ANY(a.path)
      )
      SELECT 1 FROM ancestors WHERE slug = t.slug
  );

-- Keep the newest row when two merged projects share the same non-empty source_ref.
WITH ranked AS (
    SELECT
        d.id,
        ROW_NUMBER() OVER (
            PARTITION BY COALESCE(m.new_slug, d.project_slug), d.source_ref
            ORDER BY d.updated_at DESC, d.created_at DESC, d.id DESC
        ) AS rn
    FROM kb_documents d
    LEFT JOIN _kb_project_merges m ON m.old_slug = d.project_slug
    WHERE d.source_ref <> ''
      AND (
          d.project_slug IN (SELECT old_slug FROM _kb_project_merges)
          OR d.project_slug IN (SELECT new_slug FROM _kb_project_merges)
      )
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
