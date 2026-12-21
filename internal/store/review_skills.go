package store

import (
	"bytes"
	"cmp"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"slices"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"go.yaml.in/yaml/v3"
)

// Limits for database-backed multi-file review skills.
const (
	MaxReviewSkillNameLen      = 128
	MaxReviewSkillFiles        = 512
	MaxReviewSkillFileBytes    = 4 << 20
	MaxReviewSkillTotalBytes   = 16 << 20
	MaxSkillFrontmatterBytes   = 64 << 10
	MaxReviewSkillOverlayBytes = 256 << 10
	ReviewSkillMainFile        = "SKILL.md"
)

// SkillFrontmatter holds the required metadata parsed from a skill's SKILL.md YAML frontmatter.
type SkillFrontmatter struct {
	Name        string
	Description string
}

// ReviewSkill represents metadata for one database-backed multi-file code review skill.
type ReviewSkill struct {
	Name         string    `json:"name"`
	Description  string    `json:"description"`
	Project      string    `json:"project,omitempty"`
	Languages    []string  `json:"languages"`
	PathPatterns []string  `json:"path_patterns"`
	Lenses       []string  `json:"lenses"`
	OverlayMD    string    `json:"overlay_md,omitempty"`
	ContentHash  string    `json:"content_hash"`
	Enabled      bool      `json:"enabled"`
	FileCount    int       `json:"file_count"`
	TotalBytes   int64     `json:"total_bytes"`
	CreatedAt    time.Time `json:"created_at"`
	UpdatedAt    time.Time `json:"updated_at"`
}

// ReviewSkillFile stores one file belonging to a review skill.
type ReviewSkillFile struct {
	SkillName  string `json:"skill_name"`
	RelPath    string `json:"rel_path"`
	Content    []byte `json:"content"`
	Executable bool   `json:"executable,omitzero"`
	SHA256     string `json:"sha256"`
}

// ReviewSkillDetail bundles skill metadata together with all stored file payloads.
type ReviewSkillDetail struct {
	Skill ReviewSkill       `json:"skill"`
	Files []ReviewSkillFile `json:"files"`
}

// ReviewSkillFileInput specifies one file uploaded into a review skill.
type ReviewSkillFileInput struct {
	RelPath    string
	Content    []byte
	Executable bool
}

// UpsertReviewSkillInput configures creating or replacing a review skill's files and optional metadata fields.
type UpsertReviewSkillInput struct {
	Name         string
	Project      *string
	Languages    *[]string
	PathPatterns *[]string
	Lenses       *[]string
	OverlayMD    *string
	Enabled      *bool
	Files        []ReviewSkillFileInput
}

// ReviewSkillFilter filters listed review skills by project, languages, file paths, lens, and enabled status.
type ReviewSkillFilter struct {
	Project                 string
	IncludeGeneral          bool
	Languages               []string
	IncludeLanguageAgnostic bool
	LanguageAgnosticOnly    bool
	FilePaths               []string
	Lens                    string
	IncludeDisabled         bool
}

type skillHashEntry struct {
	relPath    string
	executable bool
	sha256Hex  string
}

// NormalizeReviewSkillName validates and canonicalizes a database-backed review skill name.
func NormalizeReviewSkillName(raw string) (string, error) {
	name := strings.ToLower(strings.TrimSpace(raw))
	if name == "" {
		return "", fmt.Errorf("%w: skill name is required", ErrInvalidInput)
	}
	if name == "krakozhia" {
		return "", fmt.Errorf("%w: skill name %q is reserved for the bundled skill", ErrInvalidInput, name)
	}
	if len(name) > MaxReviewSkillNameLen {
		return "", fmt.Errorf("%w: skill name %q exceeds %d bytes", ErrInvalidInput, raw, MaxReviewSkillNameLen)
	}
	for i := range len(name) {
		ch := name[i]
		isAlnum := (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9')
		if i == 0 && !isAlnum {
			return "", fmt.Errorf("%w: invalid skill name %q", ErrInvalidInput, raw)
		}
		if !isAlnum && ch != '.' && ch != '_' && ch != '-' {
			return "", fmt.Errorf("%w: invalid skill name %q", ErrInvalidInput, raw)
		}
	}
	return name, nil
}

// ParseSkillFrontmatter parses the YAML frontmatter header from SKILL.md bytes.
func ParseSkillFrontmatter(raw []byte) (SkillFrontmatter, error) {
	trimmed := bytes.TrimPrefix(raw, []byte("\xef\xbb\xbf"))
	trimmed = bytes.ReplaceAll(trimmed, []byte("\r\n"), []byte("\n"))
	rest, ok := bytes.CutPrefix(trimmed, []byte("---\n"))
	if !ok {
		return SkillFrontmatter{}, fmt.Errorf("%w: SKILL.md must start with YAML frontmatter delimiter ---", ErrInvalidInput)
	}
	if len(rest) > MaxSkillFrontmatterBytes {
		rest = rest[:MaxSkillFrontmatterBytes]
	}

	headerEnd := -1
	offset := 0
	for offset < len(rest) {
		line := rest[offset:]
		nl := bytes.IndexByte(line, '\n')
		var content []byte
		nextOffset := len(rest)
		if nl >= 0 {
			content = line[:nl]
			nextOffset = offset + nl + 1
		} else {
			content = line
		}
		if bytes.Equal(bytes.TrimRight(content, " \t"), []byte("---")) {
			headerEnd = offset
			break
		}
		offset = nextOffset
	}
	if headerEnd < 0 {
		return SkillFrontmatter{}, fmt.Errorf("%w: SKILL.md frontmatter is missing closing --- delimiter", ErrInvalidInput)
	}

	var parsed struct {
		Name        string `yaml:"name"`
		Description string `yaml:"description"`
	}
	if err := yaml.Unmarshal(rest[:headerEnd], &parsed); err != nil {
		return SkillFrontmatter{}, fmt.Errorf("%w: invalid SKILL.md YAML frontmatter: %w", ErrInvalidInput, err)
	}
	return SkillFrontmatter{
		Name:        strings.TrimSpace(parsed.Name),
		Description: strings.Join(strings.Fields(parsed.Description), " "),
	}, nil
}

// ValidateSkillFrontmatter enforces that SKILL.md defines a name matching expectedName and a non-empty description.
func ValidateSkillFrontmatter(expectedName string, skillMD []byte) (SkillFrontmatter, error) {
	wantName, err := NormalizeReviewSkillName(expectedName)
	if err != nil {
		return SkillFrontmatter{}, err
	}
	fm, err := ParseSkillFrontmatter(skillMD)
	if err != nil {
		return SkillFrontmatter{}, err
	}
	if fm.Name == "" {
		return SkillFrontmatter{}, fmt.Errorf("%w: SKILL.md frontmatter must set a non-empty name", ErrInvalidInput)
	}
	if fm.Name != wantName {
		return SkillFrontmatter{}, fmt.Errorf("%w: SKILL.md frontmatter name %q does not match skill directory %q", ErrInvalidInput, fm.Name, wantName)
	}
	if fm.Description == "" {
		return SkillFrontmatter{}, fmt.Errorf("%w: SKILL.md frontmatter must set a non-empty description", ErrInvalidInput)
	}
	return fm, nil
}

// SHA256Hex computes the lowercase SHA-256 hex digest of data.
func SHA256Hex(data []byte) string {
	sum := sha256.Sum256(data)
	return hex.EncodeToString(sum[:])
}

// ComputeReviewSkillContentHash computes a deterministic SHA-256 digest covering files and overlay_md.
func ComputeReviewSkillContentHash(files []ReviewSkillFile, overlayMD string) string {
	entries := make([]skillHashEntry, len(files))
	for i := range files {
		entries[i] = skillHashEntry{
			relPath:    files[i].RelPath,
			executable: files[i].Executable,
			sha256Hex:  files[i].SHA256,
		}
	}
	return hashSkillEntries(entries, overlayMD)
}

// ComputeReviewSkillInputHash computes the deterministic SHA-256 digest for pending upload files and overlay_md.
func ComputeReviewSkillInputHash(files []ReviewSkillFileInput, overlayMD string) string {
	entries := make([]skillHashEntry, len(files))
	for i := range files {
		entries[i] = skillHashEntry{
			relPath:    files[i].RelPath,
			executable: files[i].Executable,
			sha256Hex:  SHA256Hex(files[i].Content),
		}
	}
	return hashSkillEntries(entries, overlayMD)
}

func hashSkillEntries(entries []skillHashEntry, overlayMD string) string {
	slices.SortFunc(entries, func(a, b skillHashEntry) int {
		return cmp.Compare(a.relPath, b.relPath)
	})
	h := sha256.New()
	_, _ = h.Write([]byte("review-skill-v1\n"))
	overlaySum := SHA256Hex([]byte(strings.TrimSpace(overlayMD)))
	_, _ = fmt.Fprintf(h, "overlay:%s\n", overlaySum)
	for i := range entries {
		e := &entries[i]
		_, _ = fmt.Fprintf(h, "%s\x00%t\x00%s\n", e.relPath, e.executable, e.sha256Hex)
	}
	return hex.EncodeToString(h.Sum(nil))
}

func prepareReviewSkillFiles(name string, inputs []ReviewSkillFileInput) ([]ReviewSkillFile, string, int64, error) {
	if len(inputs) == 0 {
		return nil, "", 0, fmt.Errorf("%w: at least one skill file is required", ErrInvalidInput)
	}
	if len(inputs) > MaxReviewSkillFiles {
		return nil, "", 0, fmt.Errorf("%w: skill %q exceeds maximum of %d files", ErrInvalidInput, name, MaxReviewSkillFiles)
	}

	seen := make(map[string]struct{}, len(inputs))
	files := make([]ReviewSkillFile, 0, len(inputs))
	var (
		totalBytes int64
		skillMD    []byte
		hasSkillMD bool
	)
	for i := range inputs {
		cleanPath, err := ValidateRelativePath(inputs[i].RelPath)
		if err != nil {
			return nil, "", 0, err
		}
		if _, dup := seen[cleanPath]; dup {
			return nil, "", 0, fmt.Errorf("%w: duplicate skill file path %q", ErrInvalidInput, cleanPath)
		}
		seen[cleanPath] = struct{}{}

		content := inputs[i].Content
		if content == nil {
			content = []byte{}
		}
		if len(content) > MaxReviewSkillFileBytes {
			return nil, "", 0, fmt.Errorf("%w: skill file %q exceeds %d bytes", ErrInvalidInput, cleanPath, MaxReviewSkillFileBytes)
		}
		totalBytes += int64(len(content))
		if totalBytes > MaxReviewSkillTotalBytes {
			return nil, "", 0, fmt.Errorf("%w: skill %q exceeds total size limit of %d bytes", ErrInvalidInput, name, MaxReviewSkillTotalBytes)
		}
		if cleanPath == ReviewSkillMainFile {
			skillMD = content
			hasSkillMD = true
		}
		files = append(files, ReviewSkillFile{
			SkillName:  name,
			RelPath:    cleanPath,
			Content:    content,
			Executable: inputs[i].Executable,
			SHA256:     SHA256Hex(content),
		})
	}
	if !hasSkillMD {
		return nil, "", 0, fmt.Errorf("%w: skill %q must include %s", ErrInvalidInput, name, ReviewSkillMainFile)
	}
	fm, err := ValidateSkillFrontmatter(name, skillMD)
	if err != nil {
		return nil, "", 0, err
	}
	slices.SortFunc(files, func(a, b ReviewSkillFile) int {
		return cmp.Compare(a.RelPath, b.RelPath)
	})
	return files, fm.Description, totalBytes, nil
}

// UpsertReviewSkill validates frontmatter and files, preserves unset metadata fields on update, and stores the skill atomically.
func (s *Store) UpsertReviewSkill(ctx context.Context, in *UpsertReviewSkillInput) (ReviewSkill, error) {
	if in == nil {
		return ReviewSkill{}, fmt.Errorf("%w: review skill input is required", ErrInvalidInput)
	}
	name, err := NormalizeReviewSkillName(in.Name)
	if err != nil {
		return ReviewSkill{}, err
	}
	files, description, totalBytes, err := prepareReviewSkillFiles(name, in.Files)
	if err != nil {
		return ReviewSkill{}, err
	}

	var (
		hasProject  bool
		normProject string
	)
	if in.Project != nil {
		normProject, err = NormalizeLearningProject(*in.Project)
		if err != nil {
			return ReviewSkill{}, err
		}
		hasProject = true
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return ReviewSkill{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	// Lock project_aliases before review_skills to match MergeProject lock order.
	if hasProject && normProject != "" {
		normProject, err = resolveProjectForWriteTx(ctx, tx, normProject)
		if err != nil {
			return ReviewSkill{}, err
		}
	}
	// Serialize concurrent first inserts per skill name because SELECT ... FOR UPDATE locks nothing on pgx.ErrNoRows.
	if _, err := tx.Exec(ctx, `SELECT pg_advisory_xact_lock(hashtextextended('review_skill:' || $1, 0))`, name); err != nil {
		return ReviewSkill{}, err
	}

	project := ""
	languages := []string{}
	pathPatterns := []string{}
	lenses := []string{}
	overlayMD := ""
	enabled := true

	var (
		existingProject      string
		existingLanguages    []string
		existingPathPatterns []string
		existingLenses       []string
		existingOverlay      string
		existingEnabled      bool
	)
	scanErr := tx.QueryRow(ctx, `
		SELECT project, languages, path_patterns, lenses, overlay_md, enabled
		FROM review_skills
		WHERE name = $1
		FOR UPDATE`, name).Scan(&existingProject, &existingLanguages, &existingPathPatterns, &existingLenses, &existingOverlay, &existingEnabled)
	switch {
	case scanErr == nil:
		project = existingProject
		if existingLanguages != nil {
			languages = existingLanguages
		}
		if existingPathPatterns != nil {
			pathPatterns = existingPathPatterns
		}
		if existingLenses != nil {
			lenses = existingLenses
		}
		overlayMD = existingOverlay
		enabled = existingEnabled
	case errors.Is(scanErr, pgx.ErrNoRows):
	default:
		return ReviewSkill{}, scanErr
	}

	if hasProject {
		project = normProject
	}
	if in.Languages != nil {
		normLangs, err := NormalizeLearningLanguages(*in.Languages)
		if err != nil {
			return ReviewSkill{}, err
		}
		languages = normLangs
	}
	if in.PathPatterns != nil {
		normPatterns, err := NormalizeReviewSkillPathPatterns(*in.PathPatterns)
		if err != nil {
			return ReviewSkill{}, err
		}
		pathPatterns = normPatterns
	}
	if in.Lenses != nil {
		normLenses, err := NormalizeReviewSkillLenses(*in.Lenses)
		if err != nil {
			return ReviewSkill{}, err
		}
		lenses = normLenses
	}
	if in.OverlayMD != nil {
		overlayMD = strings.TrimSpace(*in.OverlayMD)
	}
	if len(overlayMD) > MaxReviewSkillOverlayBytes {
		return ReviewSkill{}, fmt.Errorf("%w: overlay_md exceeds %d bytes", ErrInvalidInput, MaxReviewSkillOverlayBytes)
	}
	if in.Enabled != nil {
		enabled = *in.Enabled
	}

	contentHash := ComputeReviewSkillContentHash(files, overlayMD)
	var skill ReviewSkill
	if err := tx.QueryRow(ctx, `
		INSERT INTO review_skills (name, description, project, languages, path_patterns, lenses, overlay_md, content_hash, enabled)
		VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
		ON CONFLICT (name) DO UPDATE SET
			description = EXCLUDED.description,
			project = EXCLUDED.project,
			languages = EXCLUDED.languages,
			path_patterns = EXCLUDED.path_patterns,
			lenses = EXCLUDED.lenses,
			overlay_md = EXCLUDED.overlay_md,
			content_hash = EXCLUDED.content_hash,
			enabled = EXCLUDED.enabled,
			updated_at = NOW()
		RETURNING name, description, project, languages, path_patterns, lenses, overlay_md, content_hash, enabled, created_at, updated_at`,
		name, description, project, languages, pathPatterns, lenses, overlayMD, contentHash, enabled,
	).Scan(
		&skill.Name,
		&skill.Description,
		&skill.Project,
		&skill.Languages,
		&skill.PathPatterns,
		&skill.Lenses,
		&skill.OverlayMD,
		&skill.ContentHash,
		&skill.Enabled,
		&skill.CreatedAt,
		&skill.UpdatedAt,
	); err != nil {
		return ReviewSkill{}, err
	}
	if skill.Languages == nil {
		skill.Languages = []string{}
	}
	if skill.PathPatterns == nil {
		skill.PathPatterns = []string{}
	}
	if skill.Lenses == nil {
		skill.Lenses = []string{}
	}

	if _, err := tx.Exec(ctx, `DELETE FROM review_skill_files WHERE skill_name = $1`, name); err != nil {
		return ReviewSkill{}, err
	}
	var batch pgx.Batch
	for i := range files {
		f := &files[i]
		batch.Queue(`
			INSERT INTO review_skill_files (skill_name, rel_path, content, executable, sha256)
			VALUES ($1, $2, $3, $4, $5)`,
			name, f.RelPath, f.Content, f.Executable, f.SHA256,
		)
	}
	br := tx.SendBatch(ctx, &batch)
	for range files {
		if _, err := br.Exec(); err != nil {
			_ = br.Close()
			return ReviewSkill{}, err
		}
	}
	if err := br.Close(); err != nil {
		return ReviewSkill{}, err
	}

	if err := tx.Commit(ctx); err != nil {
		return ReviewSkill{}, err
	}
	skill.FileCount = len(files)
	skill.TotalBytes = totalBytes
	return skill, nil
}

// ListReviewSkills returns stored review skills matching filter ordered by name.
func (s *Store) ListReviewSkills(ctx context.Context, filter ReviewSkillFilter) ([]ReviewSkill, error) {
	projectMode := "all"
	projectVal := ""
	if rawProject := strings.TrimSpace(filter.Project); rawProject != "" {
		if strings.EqualFold(rawProject, "general") {
			projectMode = "general"
		} else {
			resolved, err := resolveProjectName(ctx, s.pool, rawProject)
			if err != nil {
				return nil, err
			}
			projectVal = resolved
			if filter.IncludeGeneral {
				projectMode = "project_or_general"
			} else {
				projectMode = "project"
			}
		}
	}

	languageMode := "all"
	filterLangs := []string{}
	if filter.LanguageAgnosticOnly {
		languageMode = "none"
	} else if len(filter.Languages) > 0 {
		normalized, err := NormalizeLearningLanguages(filter.Languages)
		if err != nil {
			return nil, err
		}
		if len(normalized) > 0 {
			filterLangs = normalized
			if filter.IncludeLanguageAgnostic {
				languageMode = "langs_or_none"
			} else {
				languageMode = "langs"
			}
		}
	}

	lensFilter := ""
	if trimmedLens := strings.TrimSpace(filter.Lens); trimmedLens != "" {
		normLenses, err := NormalizeReviewSkillLenses([]string{trimmedLens})
		if err != nil {
			return nil, err
		}
		lensFilter = normLenses[0]
	}
	hasFilePaths := len(filter.FilePaths) > 0

	rows, err := s.pool.Query(ctx, `
		SELECT
			s.name,
			s.description,
			s.project,
			s.languages,
			s.path_patterns,
			s.lenses,
			s.overlay_md,
			s.content_hash,
			s.enabled,
			COALESCE(f.file_count, 0),
			COALESCE(f.total_bytes, 0),
			s.created_at,
			s.updated_at
		FROM review_skills s
		LEFT JOIN (
			SELECT
				skill_name,
				COUNT(*)::int AS file_count,
				COALESCE(SUM(octet_length(content)), 0)::bigint AS total_bytes
			FROM review_skill_files
			GROUP BY skill_name
		) f ON f.skill_name = s.name
		WHERE ($1::boolean OR s.enabled = TRUE)
		  AND (
			$2 = 'all'
			OR ($2 = 'general' AND s.project = '')
			OR ($2 = 'project' AND s.project = $3)
			OR ($2 = 'project_or_general' AND s.project IN ('', $3))
		  )
		  AND (
			($7::boolean AND cardinality(s.path_patterns) > 0)
			OR $4 = 'all'
			OR ($4 = 'none' AND cardinality(s.languages) = 0)
			OR ($4 = 'langs' AND s.languages && $5::text[])
			OR ($4 = 'langs_or_none' AND (cardinality(s.languages) = 0 OR s.languages && $5::text[]))
		  )
		  AND ($6 = '' OR cardinality(s.lenses) = 0 OR $6 = ANY(s.lenses))
		ORDER BY s.name ASC`,
		filter.IncludeDisabled,
		projectMode,
		projectVal,
		languageMode,
		filterLangs,
		lensFilter,
		hasFilePaths,
	)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []ReviewSkill{}
	for rows.Next() {
		var sk ReviewSkill
		if err := rows.Scan(
			&sk.Name,
			&sk.Description,
			&sk.Project,
			&sk.Languages,
			&sk.PathPatterns,
			&sk.Lenses,
			&sk.OverlayMD,
			&sk.ContentHash,
			&sk.Enabled,
			&sk.FileCount,
			&sk.TotalBytes,
			&sk.CreatedAt,
			&sk.UpdatedAt,
		); err != nil {
			return nil, err
		}
		if sk.Languages == nil {
			sk.Languages = []string{}
		}
		if sk.PathPatterns == nil {
			sk.PathPatterns = []string{}
		}
		if sk.Lenses == nil {
			sk.Lenses = []string{}
		}
		if hasFilePaths && !ReviewSkillMatchesFilter(sk, filter.FilePaths, filterLangs, filter.IncludeLanguageAgnostic, filter.LanguageAgnosticOnly, lensFilter) {
			continue
		}
		out = append(out, sk)
	}
	if err := rows.Err(); err != nil {
		return nil, err
	}
	return out, nil
}

// GetReviewSkill fetches one review skill together with all stored file payloads.
func (s *Store) GetReviewSkill(ctx context.Context, rawName string) (ReviewSkillDetail, error) {
	name, err := NormalizeReviewSkillName(rawName)
	if err != nil {
		return ReviewSkillDetail{}, err
	}
	tx, err := s.pool.BeginTx(ctx, pgx.TxOptions{IsoLevel: pgx.RepeatableRead, AccessMode: pgx.ReadOnly})
	if err != nil {
		return ReviewSkillDetail{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var sk ReviewSkill
	err = tx.QueryRow(ctx, `
		SELECT name, description, project, languages, path_patterns, lenses, overlay_md, content_hash, enabled, created_at, updated_at
		FROM review_skills
		WHERE name = $1`, name).Scan(
		&sk.Name,
		&sk.Description,
		&sk.Project,
		&sk.Languages,
		&sk.PathPatterns,
		&sk.Lenses,
		&sk.OverlayMD,
		&sk.ContentHash,
		&sk.Enabled,
		&sk.CreatedAt,
		&sk.UpdatedAt,
	)
	if errors.Is(err, pgx.ErrNoRows) {
		return ReviewSkillDetail{}, fmt.Errorf("%w: review skill %q", ErrNotFound, name)
	}
	if err != nil {
		return ReviewSkillDetail{}, err
	}
	if sk.Languages == nil {
		sk.Languages = []string{}
	}
	if sk.PathPatterns == nil {
		sk.PathPatterns = []string{}
	}
	if sk.Lenses == nil {
		sk.Lenses = []string{}
	}

	rows, err := tx.Query(ctx, `
		SELECT skill_name, rel_path, content, executable, sha256
		FROM review_skill_files
		WHERE skill_name = $1
		ORDER BY rel_path COLLATE "C" ASC`, name)
	if err != nil {
		return ReviewSkillDetail{}, err
	}
	defer rows.Close()

	files := []ReviewSkillFile{}
	var totalBytes int64
	for rows.Next() {
		var f ReviewSkillFile
		if err := rows.Scan(&f.SkillName, &f.RelPath, &f.Content, &f.Executable, &f.SHA256); err != nil {
			return ReviewSkillDetail{}, err
		}
		totalBytes += int64(len(f.Content))
		files = append(files, f)
	}
	if err := rows.Err(); err != nil {
		return ReviewSkillDetail{}, err
	}
	if err := tx.Commit(ctx); err != nil {
		return ReviewSkillDetail{}, err
	}
	sk.FileCount = len(files)
	sk.TotalBytes = totalBytes
	return ReviewSkillDetail{Skill: sk, Files: files}, nil
}

// DeleteReviewSkill deletes one review skill and cascades to its stored files.
func (s *Store) DeleteReviewSkill(ctx context.Context, rawName string) (bool, error) {
	name, err := NormalizeReviewSkillName(rawName)
	if err != nil {
		return false, err
	}
	tag, err := s.pool.Exec(ctx, `DELETE FROM review_skills WHERE name = $1`, name)
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}
