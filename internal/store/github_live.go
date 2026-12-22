package store

import (
	"cmp"
	"context"
	"encoding/base64"
	"errors"
	"fmt"
	"slices"
	"strconv"
	"strings"
	"time"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/pgconn"
)

const (
	defaultGitHubItemsPageLimit = 50
	maxGitHubItemsPageLimit     = 200

	githubRepoSelectColumns = `full_name, owner, name, project, description, is_private, is_archived,
		has_discussions, pushed_at, last_synced_at, sync_hash, updated_at,
		installation_id, default_branch, html_url, visibility, topics,
		primary_language, stargazers_count, forks_count, open_issues_count,
		open_prs_count, latest_release_tag, latest_release_at, last_webhook_at`

	githubItemSelectColumns = `id, repo_full_name, owner, project, kind, number, state, issue_type,
		title, body, labels, milestone_title, parent_number,
		sub_issues_total, sub_issues_completed, url, content_hash,
		github_created_at, github_updated_at, synced_at,
		author_login, assignees, requested_reviewers, is_draft,
		head_ref, head_sha, base_ref, base_sha,
		additions, deletions, changed_files, mergeable_state,
		review_decision, checks_state, checks_passed, checks_failed,
		checks_pending, comment_count, closed_at, merged_at`

	githubItemQualifiedSelectColumns = `i.id, i.repo_full_name, i.owner, i.project, i.kind, i.number, i.state, i.issue_type,
		i.title, i.body, i.labels, i.milestone_title, i.parent_number,
		i.sub_issues_total, i.sub_issues_completed, i.url, i.content_hash,
		i.github_created_at, i.github_updated_at, i.synced_at,
		i.author_login, i.assignees, i.requested_reviewers, i.is_draft,
		i.head_ref, i.head_sha, i.base_ref, i.base_sha,
		i.additions, i.deletions, i.changed_files, i.mergeable_state,
		i.review_decision, i.checks_state, i.checks_passed, i.checks_failed,
		i.checks_pending, i.comment_count, i.closed_at, i.merged_at`

	githubCommentSelectColumns = `id, item_id, repo_full_name, comment_kind, github_id, thread_id,
		in_reply_to_id, author_login, author_association, body, review_state,
		path, line, side, diff_hunk, commit_sha, is_resolved, url,
		github_created_at, github_updated_at`

	githubCheckRunSelectColumns = `id, repo_full_name, head_sha, source_kind, name, app_name, status,
		conclusion, details_url, summary, started_at, completed_at, updated_at`
)

// GitHubInstallation represents one GitHub App installation record.
type GitHubInstallation struct {
	ID           int64      `json:"id"`
	AccountLogin string     `json:"account_login"`
	AccountType  string     `json:"account_type"`
	SuspendedAt  *time.Time `json:"suspended_at,omitempty"`
	RemovedAt    *time.Time `json:"removed_at,omitempty"`
	UpdatedAt    time.Time  `json:"updated_at"`
}

// GitHubWebhookDelivery tracks one webhook delivery for deduplication and health reporting.
type GitHubWebhookDelivery struct {
	DeliveryID   string     `json:"delivery_id"`
	Event        string     `json:"event"`
	Action       string     `json:"action"`
	RepoFullName string     `json:"repo_full_name"`
	ReceivedAt   time.Time  `json:"received_at"`
	ProcessedAt  *time.Time `json:"processed_at,omitempty"`
	ErrorText    string     `json:"error_text"`
}

// GitHubComment represents an issue comment, PR review summary, inline review comment, or discussion comment.
type GitHubComment struct {
	ID                string    `json:"id"`
	ItemID            string    `json:"item_id"`
	RepoFullName      string    `json:"repo_full_name"`
	CommentKind       string    `json:"comment_kind"`
	GitHubID          int64     `json:"github_id"`
	ThreadID          string    `json:"thread_id"`
	InReplyToID       *int64    `json:"in_reply_to_id,omitempty"`
	AuthorLogin       string    `json:"author_login"`
	AuthorAssociation string    `json:"author_association"`
	Body              string    `json:"body"`
	ReviewState       string    `json:"review_state"`
	Path              string    `json:"path"`
	Line              *int      `json:"line,omitempty"`
	Side              string    `json:"side"`
	DiffHunk          string    `json:"diff_hunk"`
	CommitSHA         string    `json:"commit_sha"`
	IsResolved        bool      `json:"is_resolved"`
	URL               string    `json:"url"`
	GitHubCreatedAt   time.Time `json:"github_created_at"`
	GitHubUpdatedAt   time.Time `json:"github_updated_at"`
}

// GitHubCheckRun represents one GitHub check run or commit status keyed by repo and head SHA.
type GitHubCheckRun struct {
	ID           string     `json:"id"`
	RepoFullName string     `json:"repo_full_name"`
	HeadSHA      string     `json:"head_sha"`
	SourceKind   string     `json:"source_kind"`
	Name         string     `json:"name"`
	AppName      string     `json:"app_name"`
	Status       string     `json:"status"`
	Conclusion   string     `json:"conclusion"`
	DetailsURL   string     `json:"details_url"`
	Summary      string     `json:"summary"`
	StartedAt    *time.Time `json:"started_at,omitempty"`
	CompletedAt  *time.Time `json:"completed_at,omitempty"`
	UpdatedAt    time.Time  `json:"updated_at"`
}

// GitHubRepoFilter narrows ListGitHubRepos queries.
type GitHubRepoFilter struct {
	Owner           string
	Project         string
	IncludeArchived bool
	Query           string
}

// GitHubItemDetail bundles a GitHub item with its parent repository, comments, and active check runs.
type GitHubItemDetail struct {
	Item      GitHubItem       `json:"item"`
	Repo      GitHubRepo       `json:"repo"`
	Comments  []GitHubComment  `json:"comments"`
	CheckRuns []GitHubCheckRun `json:"check_runs"`
}

// UpsertGitHubItemResult reports persistence changes from UpsertGitHubItemFromWebhook.
type UpsertGitHubItemResult struct {
	Changed            bool       `json:"changed"`
	ContentChanged     bool       `json:"content_changed"`
	Item               GitHubItem `json:"item"`
	CheckRollupChanged bool       `json:"check_rollup_changed"`
	OpenCountsChanged  bool       `json:"open_counts_changed"`
}

// UpsertGitHubInstallation inserts or updates a GitHub App installation.
func (s *Store) UpsertGitHubInstallation(ctx context.Context, inst GitHubInstallation) error {
	login := strings.TrimSpace(inst.AccountLogin)
	if inst.ID <= 0 || login == "" {
		return fmt.Errorf("%w: positive installation id and account_login are required", ErrInvalidInput)
	}
	switch inst.AccountType {
	case "Organization", "User":
	default:
		return fmt.Errorf("%w: invalid account_type %q", ErrInvalidInput, inst.AccountType)
	}
	_, err := s.pool.Exec(ctx, `
		INSERT INTO github_installations (id, account_login, account_type, suspended_at, removed_at, updated_at)
		VALUES ($1, $2, $3, $4, $5, NOW())
		ON CONFLICT (id) DO UPDATE SET
			account_login = EXCLUDED.account_login,
			account_type = EXCLUDED.account_type,
			suspended_at = EXCLUDED.suspended_at,
			removed_at = EXCLUDED.removed_at,
			updated_at = NOW()`,
		inst.ID, login, inst.AccountType, inst.SuspendedAt, inst.RemovedAt)
	return err
}

// MarkGitHubInstallationRemoved sets suspended_at and/or removed_at without deleting historical rows.
func (s *Store) MarkGitHubInstallationRemoved(ctx context.Context, id int64, suspendedAt, removedAt *time.Time) error {
	if id <= 0 {
		return fmt.Errorf("%w: positive installation id is required", ErrInvalidInput)
	}
	_, err := s.pool.Exec(ctx, `
		UPDATE github_installations
		SET suspended_at = COALESCE($2, suspended_at),
		    removed_at = COALESCE($3, removed_at),
		    updated_at = NOW()
		WHERE id = $1`, id, suspendedAt, removedAt)
	return err
}

// ListGitHubInstallations returns stored GitHub App installations ordered by account login.
func (s *Store) ListGitHubInstallations(ctx context.Context, includeRemoved bool) ([]GitHubInstallation, error) {
	rows, err := s.pool.Query(ctx, `
		SELECT id, account_login, account_type, suspended_at, removed_at, updated_at
		FROM github_installations
		WHERE ($1 OR removed_at IS NULL)
		ORDER BY account_login ASC, id ASC`, includeRemoved)
	if err != nil {
		return nil, err
	}
	defer rows.Close()

	out := []GitHubInstallation{}
	for rows.Next() {
		var inst GitHubInstallation
		if err := rows.Scan(&inst.ID, &inst.AccountLogin, &inst.AccountType, &inst.SuspendedAt, &inst.RemovedAt, &inst.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, inst)
	}
	return out, rows.Err()
}

// InsertWebhookDelivery records a webhook delivery ID and returns false on duplicate delivery.
func (s *Store) InsertWebhookDelivery(ctx context.Context, d GitHubWebhookDelivery) (bool, error) {
	deliveryID := strings.TrimSpace(d.DeliveryID)
	event := strings.TrimSpace(d.Event)
	if deliveryID == "" || event == "" {
		return false, fmt.Errorf("%w: delivery_id and event are required", ErrInvalidInput)
	}
	receivedAt := d.ReceivedAt
	if receivedAt.IsZero() {
		receivedAt = time.Now().UTC()
	}
	tag, err := s.pool.Exec(ctx, `
		INSERT INTO github_webhook_deliveries (delivery_id, event, action, repo_full_name, received_at)
		VALUES ($1, $2, $3, $4, $5)
		ON CONFLICT (delivery_id) DO NOTHING`,
		deliveryID, event, strings.TrimSpace(d.Action), strings.TrimSpace(d.RepoFullName), receivedAt.UTC())
	if err != nil {
		return false, err
	}
	return tag.RowsAffected() > 0, nil
}

// FinishWebhookDelivery marks a recorded delivery as processed with an optional error message.
func (s *Store) FinishWebhookDelivery(ctx context.Context, deliveryID, errText string) error {
	_, err := s.pool.Exec(ctx, `
		UPDATE github_webhook_deliveries
		SET processed_at = NOW(),
		    error_text = $2
		WHERE delivery_id = $1`, strings.TrimSpace(deliveryID), errText)
	return err
}

// LastGitHubWebhookAt returns the most recent webhook delivery timestamp, or nil when none exist.
func (s *Store) LastGitHubWebhookAt(ctx context.Context) (*time.Time, error) {
	var ts *time.Time
	if err := s.pool.QueryRow(ctx, `SELECT max(received_at) FROM github_webhook_deliveries`).Scan(&ts); err != nil {
		return nil, err
	}
	return ts, nil
}

// UpsertGitHubRepoLive stores full repository metadata while preserving rollups and unset project/release fields.
func (s *Store) UpsertGitHubRepoLive(ctx context.Context, r GitHubRepo) error {
	owner, name, ok := ParseGitHubRepo(r.FullName)
	if !ok {
		return fmt.Errorf("%w: invalid github repo %q", ErrInvalidInput, r.FullName)
	}
	full := owner + "/" + name
	rawProject := strings.TrimSpace(r.Project)
	projectExplicit := rawProject != ""
	project := cmp.Or(rawProject, name)
	topics := r.Topics
	if topics == nil {
		topics = []string{}
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	project, err = resolveProjectForWriteTx(ctx, tx, project)
	if err != nil {
		return err
	}

	if _, err := tx.Exec(ctx, `
		INSERT INTO github_repos (
			full_name, owner, name, project, description, is_private, is_archived,
			has_discussions, pushed_at, last_synced_at, sync_hash, updated_at,
			installation_id, default_branch, html_url, visibility, topics,
			primary_language, stargazers_count, forks_count, open_issues_count,
			open_prs_count, latest_release_tag, latest_release_at, last_webhook_at
		) VALUES (
			$1, $2, $3, $4, $5, $6, $7,
			$8, $9, $10, $11, NOW(),
			(SELECT id FROM github_installations WHERE id = $12), $13, $14, $15, $16,
			$17, $18, $19, $20,
			$21, $22, $23, $24
		)
		ON CONFLICT (full_name) DO UPDATE SET
			owner = EXCLUDED.owner,
			name = EXCLUDED.name,
			project = CASE WHEN $25 THEN EXCLUDED.project ELSE github_repos.project END,
			description = EXCLUDED.description,
			is_private = EXCLUDED.is_private,
			is_archived = EXCLUDED.is_archived,
			has_discussions = EXCLUDED.has_discussions,
			pushed_at = COALESCE(EXCLUDED.pushed_at, github_repos.pushed_at),
			last_synced_at = COALESCE(EXCLUDED.last_synced_at, github_repos.last_synced_at),
			sync_hash = CASE WHEN EXCLUDED.sync_hash <> '' THEN EXCLUDED.sync_hash ELSE github_repos.sync_hash END,
			installation_id = COALESCE(EXCLUDED.installation_id, github_repos.installation_id),
			default_branch = CASE WHEN EXCLUDED.default_branch <> '' THEN EXCLUDED.default_branch ELSE github_repos.default_branch END,
			html_url = CASE WHEN EXCLUDED.html_url <> '' THEN EXCLUDED.html_url ELSE github_repos.html_url END,
			visibility = CASE WHEN EXCLUDED.visibility <> '' THEN EXCLUDED.visibility ELSE github_repos.visibility END,
			topics = EXCLUDED.topics,
			primary_language = CASE WHEN EXCLUDED.primary_language <> '' THEN EXCLUDED.primary_language ELSE github_repos.primary_language END,
			stargazers_count = EXCLUDED.stargazers_count,
			forks_count = EXCLUDED.forks_count,
			latest_release_tag = CASE WHEN EXCLUDED.latest_release_tag <> '' THEN EXCLUDED.latest_release_tag ELSE github_repos.latest_release_tag END,
			latest_release_at = COALESCE(EXCLUDED.latest_release_at, github_repos.latest_release_at),
			last_webhook_at = COALESCE(EXCLUDED.last_webhook_at, github_repos.last_webhook_at),
			updated_at = NOW()`,
		full, owner, name, project, r.Description, r.IsPrivate, r.IsArchived,
		r.HasDiscussions, r.PushedAt, r.LastSyncedAt, r.SyncHash,
		r.InstallationID, r.DefaultBranch, r.HTMLURL, r.Visibility, topics,
		r.PrimaryLanguage, r.StargazersCount, r.ForksCount, r.OpenIssuesCount,
		r.OpenPRsCount, r.LatestReleaseTag, r.LatestReleaseAt, r.LastWebhookAt,
		projectExplicit); err != nil {
		return err
	}
	if projectExplicit && project != name {
		if err := upsertProjectRepoTx(ctx, tx, project, full); err != nil {
			return err
		}
	}
	return tx.Commit(ctx)
}

// ListGitHubRepos returns tracked repositories filtered by owner, project, archival status, and substring query.
func (s *Store) ListGitHubRepos(ctx context.Context, f GitHubRepoFilter) ([]GitHubRepo, error) {
	project, err := resolveProjectName(ctx, s.pool, f.Project)
	if err != nil {
		return nil, err
	}
	query := strings.TrimSpace(f.Query)
	owner := strings.TrimSpace(f.Owner)
	rows, err := s.pool.Query(ctx, `
		SELECT `+githubRepoSelectColumns+`
		FROM github_repos
		WHERE ($1 = '' OR lower(owner) = lower($1))
		  AND ($2 = '' OR project = $2 OR EXISTS (
				SELECT 1 FROM project_repos pr
				WHERE pr.project = $2 AND pr.repo_full_name = github_repos.full_name
		      ))
		  AND ($3 OR NOT is_archived)
		  AND ($4 = '' OR strpos(lower(full_name), lower($4)) > 0
		       OR strpos(lower(description), lower($4)) > 0
		       OR strpos(lower(project), lower($4)) > 0)
		ORDER BY (open_prs_count + open_issues_count) DESC, full_name ASC`,
		owner, project, f.IncludeArchived, query)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanGitHubRepos(rows)
}

// ClearRepoInstallation clears installation_id when it still matches installationID.
func (s *Store) ClearRepoInstallation(ctx context.Context, repoFullName string, installationID int64) error {
	_, err := s.pool.Exec(ctx, `
		UPDATE github_repos
		SET installation_id = NULL,
		    updated_at = NOW()
		WHERE full_name = $1 AND installation_id = $2`, strings.TrimSpace(repoFullName), installationID)
	return err
}

// UpsertGitHubMilestone inserts or updates one repository milestone without touching sibling milestones.
func (s *Store) UpsertGitHubMilestone(ctx context.Context, m GitHubMilestone) error {
	owner, name, ok := ParseGitHubRepo(m.RepoFullName)
	if !ok {
		return fmt.Errorf("%w: invalid repo_full_name %q", ErrInvalidInput, m.RepoFullName)
	}
	title := strings.TrimSpace(m.Title)
	if m.Number <= 0 || title == "" {
		return fmt.Errorf("%w: positive milestone number and title are required", ErrInvalidInput)
	}
	full := owner + "/" + name
	state := cmp.Or(strings.ToLower(strings.TrimSpace(m.State)), "open")
	updated := m.UpdatedAt
	if updated.IsZero() {
		updated = time.Now().UTC()
	}
	_, err := s.pool.Exec(ctx, `
		INSERT INTO github_milestones (
			repo_full_name, number, title, description, state, due_on,
			open_issues, closed_issues, updated_at
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
		ON CONFLICT (repo_full_name, number) DO UPDATE SET
			title = EXCLUDED.title,
			description = EXCLUDED.description,
			state = EXCLUDED.state,
			due_on = EXCLUDED.due_on,
			open_issues = EXCLUDED.open_issues,
			closed_issues = EXCLUDED.closed_issues,
			updated_at = EXCLUDED.updated_at`,
		full, m.Number, title, m.Description, state, m.DueOn,
		m.OpenIssues, m.ClosedIssues, updated.UTC())
	return err
}

// DeleteGitHubMilestone removes one repository milestone without touching sibling milestones.
func (s *Store) DeleteGitHubMilestone(ctx context.Context, repoFullName string, number int) error {
	owner, name, ok := ParseGitHubRepo(repoFullName)
	if !ok || number <= 0 {
		return fmt.Errorf("%w: valid repo_full_name and positive milestone number are required", ErrInvalidInput)
	}
	_, err := s.pool.Exec(ctx, `
		DELETE FROM github_milestones
		WHERE repo_full_name = $1 AND number = $2`, owner+"/"+name, number)
	return err
}

type existingGitHubItem struct {
	exists             bool
	contentHash        string
	project            string
	state              string
	url                string
	issueType          string
	parentNumber       *int
	subIssuesTotal     int
	subIssuesCompleted int
	authorLogin        string
	assignees          []string
	requestedReviewers []string
	isDraft            bool
	headRef            string
	headSHA            string
	baseRef            string
	baseSHA            string
	additions          int
	deletions          int
	changedFiles       int
	mergeableState     string
	reviewDecision     string
	checksState        string
	checksPassed       int
	checksFailed       int
	checksPending      int
	commentCount       int
	closedAt           *time.Time
	mergedAt           *time.Time
}

// UpsertGitHubItemFromWebhook upserts an item from a webhook or reconciler payload, preserving GraphQL-only
// fields when requested, recomputing check rollups and repo open counts, and enqueueing embeddings only on hash change.
func (s *Store) UpsertGitHubItemFromWebhook(ctx context.Context, it GitHubItem, preserveGraphQLFields bool) (UpsertGitHubItemResult, error) {
	owner, name, ok := ParseGitHubRepo(it.RepoFullName)
	if !ok {
		return UpsertGitHubItemResult{}, fmt.Errorf("%w: invalid repo_full_name %q", ErrInvalidInput, it.RepoFullName)
	}
	full := owner + "/" + name
	kind := strings.ToLower(strings.TrimSpace(it.Kind))
	switch kind {
	case "issue", "pr", "discussion":
	default:
		return UpsertGitHubItemResult{}, fmt.Errorf("%w: invalid github item kind %q", ErrInvalidInput, it.Kind)
	}
	if it.Number <= 0 || strings.TrimSpace(it.Title) == "" {
		return UpsertGitHubItemResult{}, fmt.Errorf("%w: number and title are required", ErrInvalidInput)
	}

	rawProject := strings.TrimSpace(it.Project)
	it.RepoFullName = full
	it.Owner = owner
	it.Kind = kind
	it.State = strings.ToLower(strings.TrimSpace(it.State))
	it.ID = cmp.Or(strings.TrimSpace(it.ID), fmt.Sprintf("%s#%s:%d", full, kind, it.Number))
	it.Labels = cleanGitHubLabels(it.Labels)
	if it.Assignees == nil {
		it.Assignees = []string{}
	}
	if it.RequestedReviewers == nil {
		it.RequestedReviewers = []string{}
	}
	if it.GitHubCreatedAt.IsZero() {
		it.GitHubCreatedAt = time.Now().UTC()
	}
	if it.GitHubUpdatedAt.IsZero() {
		it.GitHubUpdatedAt = it.GitHubCreatedAt
	}
	it.GitHubCreatedAt = it.GitHubCreatedAt.UTC()
	it.GitHubUpdatedAt = it.GitHubUpdatedAt.UTC()

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return UpsertGitHubItemResult{}, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	project, err := resolveProjectForWriteTx(ctx, tx, cmp.Or(rawProject, name))
	if err != nil {
		return UpsertGitHubItemResult{}, err
	}

	prev, err := loadExistingGitHubItemForUpdate(ctx, tx, it.ID)
	if err != nil {
		return UpsertGitHubItemResult{}, err
	}
	if prev.exists {
		if rawProject == "" {
			project = prev.project
		}
		if preserveGraphQLFields {
			if it.IssueType == "" {
				it.IssueType = prev.issueType
			}
			it.ParentNumber = prev.parentNumber
			it.SubIssuesTotal = prev.subIssuesTotal
			it.SubIssuesCompleted = prev.subIssuesCompleted
		}
		if it.ReviewDecision == "" && (preserveGraphQLFields || prev.reviewDecision != "review_required") {
			it.ReviewDecision = prev.reviewDecision
		}
		if prev.commentCount > 0 {
			it.CommentCount = prev.commentCount
		}
	}
	it.Project = project

	if preserveGraphQLFields || strings.TrimSpace(it.ContentHash) == "" {
		it.ContentHash = HashGitHubItem(it)
	} else {
		it.ContentHash = strings.TrimSpace(it.ContentHash)
	}

	if kind == "pr" && it.HeadSHA != "" {
		state, passed, failed, pending, err := recomputeCheckRollupValuesTx(ctx, tx, full, it.HeadSHA)
		if err != nil {
			return UpsertGitHubItemResult{}, err
		}
		it.ChecksState = state
		it.ChecksPassed = passed
		it.ChecksFailed = failed
		it.ChecksPending = pending
	} else {
		it.ChecksState = ""
		it.ChecksPassed = 0
		it.ChecksFailed = 0
		it.ChecksPending = 0
	}

	contentChanged := !prev.exists || prev.contentHash != it.ContentHash
	checkRollupChanged := (!prev.exists && (it.ChecksState != "" || it.ChecksPassed > 0 || it.ChecksFailed > 0 || it.ChecksPending > 0)) ||
		(prev.exists && (prev.checksState != it.ChecksState ||
			prev.checksPassed != it.ChecksPassed ||
			prev.checksFailed != it.ChecksFailed ||
			prev.checksPending != it.ChecksPending))
	metaChanged := prev.exists && gitHubItemMetaChanged(&prev, &it)
	changed := contentChanged || metaChanged || checkRollupChanged

	labelsText := strings.Join(it.Labels, " ")
	var syncedAt time.Time
	err = tx.QueryRow(ctx, `
		INSERT INTO github_items (
			id, repo_full_name, owner, project, kind, number, state, issue_type,
			title, body, labels, labels_text, milestone_title, parent_number,
			sub_issues_total, sub_issues_completed, url, content_hash,
			github_created_at, github_updated_at, synced_at,
			author_login, assignees, requested_reviewers, is_draft,
			head_ref, head_sha, base_ref, base_sha,
			additions, deletions, changed_files, mergeable_state,
			review_decision, checks_state, checks_passed, checks_failed,
			checks_pending, comment_count, closed_at, merged_at
		) VALUES (
			$1, $2, $3, $4, $5, $6, $7, $8,
			$9, $10, $11, $12, $13, $14,
			$15, $16, $17, $18,
			$19, $20, NOW(),
			$21, $22, $23, $24,
			$25, $26, $27, $28,
			$29, $30, $31, $32,
			$33, $34, $35, $36,
			$37, $38, $39, $40
		)
		ON CONFLICT (id) DO UPDATE SET
			owner = EXCLUDED.owner,
			project = EXCLUDED.project,
			state = EXCLUDED.state,
			issue_type = EXCLUDED.issue_type,
			title = EXCLUDED.title,
			body = EXCLUDED.body,
			labels = EXCLUDED.labels,
			labels_text = EXCLUDED.labels_text,
			milestone_title = EXCLUDED.milestone_title,
			parent_number = EXCLUDED.parent_number,
			sub_issues_total = EXCLUDED.sub_issues_total,
			sub_issues_completed = EXCLUDED.sub_issues_completed,
			url = EXCLUDED.url,
			content_hash = EXCLUDED.content_hash,
			embedding = CASE
				WHEN EXCLUDED.content_hash <> github_items.content_hash THEN NULL
				ELSE github_items.embedding
			END,
			github_updated_at = EXCLUDED.github_updated_at,
			synced_at = NOW(),
			author_login = EXCLUDED.author_login,
			assignees = EXCLUDED.assignees,
			requested_reviewers = EXCLUDED.requested_reviewers,
			is_draft = EXCLUDED.is_draft,
			head_ref = EXCLUDED.head_ref,
			head_sha = EXCLUDED.head_sha,
			base_ref = EXCLUDED.base_ref,
			base_sha = EXCLUDED.base_sha,
			additions = EXCLUDED.additions,
			deletions = EXCLUDED.deletions,
			changed_files = EXCLUDED.changed_files,
			mergeable_state = EXCLUDED.mergeable_state,
			review_decision = EXCLUDED.review_decision,
			checks_state = EXCLUDED.checks_state,
			checks_passed = EXCLUDED.checks_passed,
			checks_failed = EXCLUDED.checks_failed,
			checks_pending = EXCLUDED.checks_pending,
			comment_count = EXCLUDED.comment_count,
			closed_at = EXCLUDED.closed_at,
			merged_at = EXCLUDED.merged_at
		RETURNING synced_at`,
		it.ID, it.RepoFullName, it.Owner, it.Project, it.Kind, it.Number, it.State, it.IssueType,
		it.Title, it.Body, it.Labels, labelsText, it.MilestoneTitle, it.ParentNumber,
		it.SubIssuesTotal, it.SubIssuesCompleted, it.URL, it.ContentHash,
		it.GitHubCreatedAt, it.GitHubUpdatedAt,
		it.AuthorLogin, it.Assignees, it.RequestedReviewers, it.IsDraft,
		it.HeadRef, it.HeadSHA, it.BaseRef, it.BaseSHA,
		it.Additions, it.Deletions, it.ChangedFiles, it.MergeableState,
		it.ReviewDecision, it.ChecksState, it.ChecksPassed, it.ChecksFailed,
		it.ChecksPending, it.CommentCount, it.ClosedAt, it.MergedAt).Scan(&syncedAt)
	if err != nil {
		return UpsertGitHubItemResult{}, err
	}
	it.SyncedAt = syncedAt

	if contentChanged {
		if err := enqueueJobTx(ctx, tx, "embed_github_item", "github", it.ID, it.Project); err != nil {
			return UpsertGitHubItemResult{}, err
		}
	}

	var openCountsChanged bool
	if !prev.exists || isOpenGitHubState(prev.state) != isOpenGitHubState(it.State) {
		openCountsChanged, err = recomputeRepoOpenCountsTx(ctx, tx, full)
		if err != nil {
			return UpsertGitHubItemResult{}, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return UpsertGitHubItemResult{}, err
	}
	return UpsertGitHubItemResult{
		Changed:            changed,
		ContentChanged:     contentChanged,
		Item:               it,
		CheckRollupChanged: checkRollupChanged,
		OpenCountsChanged:  openCountsChanged,
	}, nil
}

func loadExistingGitHubItemForUpdate(ctx context.Context, tx pgx.Tx, id string) (existingGitHubItem, error) {
	var prev existingGitHubItem
	err := tx.QueryRow(ctx, `
		SELECT content_hash, project, state, url,
		       issue_type, parent_number, sub_issues_total, sub_issues_completed,
		       author_login, assignees, requested_reviewers, is_draft,
		       head_ref, head_sha, base_ref, base_sha,
		       additions, deletions, changed_files, mergeable_state,
		       review_decision, checks_state, checks_passed, checks_failed,
		       checks_pending, comment_count, closed_at, merged_at
		FROM github_items
		WHERE id = $1
		FOR UPDATE`, id).Scan(
		&prev.contentHash, &prev.project, &prev.state, &prev.url,
		&prev.issueType, &prev.parentNumber, &prev.subIssuesTotal, &prev.subIssuesCompleted,
		&prev.authorLogin, &prev.assignees, &prev.requestedReviewers, &prev.isDraft,
		&prev.headRef, &prev.headSHA, &prev.baseRef, &prev.baseSHA,
		&prev.additions, &prev.deletions, &prev.changedFiles, &prev.mergeableState,
		&prev.reviewDecision, &prev.checksState, &prev.checksPassed, &prev.checksFailed,
		&prev.checksPending, &prev.commentCount, &prev.closedAt, &prev.mergedAt)
	if errors.Is(err, pgx.ErrNoRows) {
		return existingGitHubItem{}, nil
	}
	if err != nil {
		return existingGitHubItem{}, err
	}
	prev.exists = true
	return prev, nil
}

func gitHubItemMetaChanged(prev *existingGitHubItem, next *GitHubItem) bool {
	return prev.project != next.Project ||
		prev.state != next.State ||
		prev.url != next.URL ||
		prev.authorLogin != next.AuthorLogin ||
		!slices.Equal(prev.assignees, next.Assignees) ||
		!slices.Equal(prev.requestedReviewers, next.RequestedReviewers) ||
		prev.isDraft != next.IsDraft ||
		prev.headRef != next.HeadRef ||
		prev.headSHA != next.HeadSHA ||
		prev.baseRef != next.BaseRef ||
		prev.baseSHA != next.BaseSHA ||
		prev.additions != next.Additions ||
		prev.deletions != next.Deletions ||
		prev.changedFiles != next.ChangedFiles ||
		prev.mergeableState != next.MergeableState ||
		prev.reviewDecision != next.ReviewDecision ||
		prev.commentCount != next.CommentCount ||
		!timePtrEqual(prev.closedAt, next.ClosedAt) ||
		!timePtrEqual(prev.mergedAt, next.MergedAt)
}

func timePtrEqual(a, b *time.Time) bool {
	if a == nil || b == nil {
		return a == b
	}
	return a.Equal(*b)
}

func isOpenGitHubState(state string) bool {
	switch strings.ToLower(strings.TrimSpace(state)) {
	case "open", "draft":
		return true
	default:
		return false
	}
}

// UpsertGitHubComment inserts or updates a comment/review row and recomputes item comment_count and review_decision.
func (s *Store) UpsertGitHubComment(ctx context.Context, c GitHubComment) (created bool, commentCount int, reviewDecision string, err error) {
	owner, name, ok := ParseGitHubRepo(c.RepoFullName)
	if !ok {
		return false, 0, "", fmt.Errorf("%w: invalid repo_full_name %q", ErrInvalidInput, c.RepoFullName)
	}
	full := owner + "/" + name
	kind := strings.ToLower(strings.TrimSpace(c.CommentKind))
	switch kind {
	case "issue", "review", "review_inline", "discussion":
	default:
		return false, 0, "", fmt.Errorf("%w: invalid comment_kind %q", ErrInvalidInput, c.CommentKind)
	}
	itemID := strings.TrimSpace(c.ItemID)
	if itemID == "" || c.GitHubID <= 0 {
		return false, 0, "", fmt.Errorf("%w: item_id and positive github_id are required", ErrInvalidInput)
	}
	id := cmp.Or(strings.TrimSpace(c.ID), fmt.Sprintf("%s#%s:%d", full, kind, c.GitHubID))
	createdAt := c.GitHubCreatedAt
	if createdAt.IsZero() {
		createdAt = time.Now().UTC()
	}
	updatedAt := c.GitHubUpdatedAt
	if updatedAt.IsZero() {
		updatedAt = createdAt
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return false, 0, "", err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var lockedID string
	if err := tx.QueryRow(ctx, `SELECT id FROM github_items WHERE id = $1 FOR UPDATE`, itemID).Scan(&lockedID); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return false, 0, "", ErrNotFound
		}
		return false, 0, "", err
	}

	if err := tx.QueryRow(ctx, `
		INSERT INTO github_comments (
			id, item_id, repo_full_name, comment_kind, github_id, thread_id,
			in_reply_to_id, author_login, author_association, body, review_state,
			path, line, side, diff_hunk, commit_sha, is_resolved, url,
			github_created_at, github_updated_at
		) VALUES (
			$1, $2, $3, $4, $5, $6,
			$7, $8, $9, $10, $11,
			$12, $13, $14, $15, $16, $17, $18,
			$19, $20
		)
		ON CONFLICT (id) DO UPDATE SET
			thread_id = CASE WHEN EXCLUDED.thread_id <> '' THEN EXCLUDED.thread_id ELSE github_comments.thread_id END,
			in_reply_to_id = COALESCE(EXCLUDED.in_reply_to_id, github_comments.in_reply_to_id),
			author_login = EXCLUDED.author_login,
			author_association = EXCLUDED.author_association,
			body = EXCLUDED.body,
			review_state = EXCLUDED.review_state,
			path = EXCLUDED.path,
			line = EXCLUDED.line,
			side = EXCLUDED.side,
			diff_hunk = EXCLUDED.diff_hunk,
			commit_sha = EXCLUDED.commit_sha,
			is_resolved = CASE WHEN EXCLUDED.thread_id <> '' THEN EXCLUDED.is_resolved ELSE github_comments.is_resolved END,
			url = EXCLUDED.url,
			github_updated_at = EXCLUDED.github_updated_at
		RETURNING (xmax = 0)`,
		id, itemID, full, kind, c.GitHubID, c.ThreadID,
		c.InReplyToID, c.AuthorLogin, c.AuthorAssociation, c.Body, c.ReviewState,
		c.Path, c.Line, c.Side, c.DiffHunk, c.CommitSHA, c.IsResolved, c.URL,
		createdAt.UTC(), updatedAt.UTC()).Scan(&created); err != nil {
		if pgErr, ok := errors.AsType[*pgconn.PgError](err); ok && pgErr.Code == "23503" {
			return false, 0, "", ErrNotFound
		}
		return false, 0, "", err
	}

	commentCount, reviewDecision, err = recomputeItemCommentRollupTx(ctx, tx, itemID)
	if err != nil {
		return false, 0, "", err
	}
	if err := tx.Commit(ctx); err != nil {
		return false, 0, "", err
	}
	return created, commentCount, reviewDecision, nil
}

// DeleteGitHubComment removes one comment row and recomputes parent item comment_count and review_decision.
func (s *Store) DeleteGitHubComment(ctx context.Context, id string) (itemID string, commentCount int, reviewDecision string, err error) {
	trimmed := strings.TrimSpace(id)
	if trimmed == "" {
		return "", 0, "", fmt.Errorf("%w: comment id is required", ErrInvalidInput)
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return "", 0, "", err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	if err := tx.QueryRow(ctx, `SELECT item_id FROM github_comments WHERE id = $1`, trimmed).Scan(&itemID); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return "", 0, "", ErrNotFound
		}
		return "", 0, "", err
	}
	if _, err := tx.Exec(ctx, `SELECT id FROM github_items WHERE id = $1 FOR UPDATE`, itemID); err != nil {
		return "", 0, "", err
	}
	tag, err := tx.Exec(ctx, `DELETE FROM github_comments WHERE id = $1`, trimmed)
	if err != nil {
		return "", 0, "", err
	}
	if tag.RowsAffected() == 0 {
		return "", 0, "", ErrNotFound
	}

	commentCount, reviewDecision, err = recomputeItemCommentRollupTx(ctx, tx, itemID)
	if err != nil {
		return "", 0, "", err
	}
	if err := tx.Commit(ctx); err != nil {
		return "", 0, "", err
	}
	return itemID, commentCount, reviewDecision, nil
}

func recomputeItemCommentRollupTx(ctx context.Context, tx pgx.Tx, itemID string) (commentCount int, reviewDecision string, err error) {
	if err := tx.QueryRow(ctx, `
		SELECT count(*)::int
		FROM github_comments
		WHERE item_id = $1
		  AND NOT (comment_kind = 'review' AND btrim(body) = '' AND upper(review_state) IN ('APPROVED', 'CHANGES_REQUESTED', 'DISMISSED'))`,
		itemID).Scan(&commentCount); err != nil {
		return 0, "", err
	}

	var hasChangesRequested, hasApproved bool
	if err := tx.QueryRow(ctx, `
		WITH latest_reviews AS (
			SELECT DISTINCT ON (lower(author_login))
			       upper(review_state) AS state
			FROM github_comments
			WHERE item_id = $1
			  AND comment_kind = 'review'
			  AND author_login <> ''
			  AND upper(review_state) IN ('APPROVED', 'CHANGES_REQUESTED', 'DISMISSED')
			ORDER BY lower(author_login), github_created_at DESC, github_id DESC
		)
		SELECT
			coalesce(bool_or(state = 'CHANGES_REQUESTED'), false),
			coalesce(bool_or(state = 'APPROVED'), false)
		FROM latest_reviews`, itemID).Scan(&hasChangesRequested, &hasApproved); err != nil {
		return 0, "", err
	}

	switch {
	case hasChangesRequested:
		reviewDecision = "changes_requested"
	case hasApproved:
		reviewDecision = "approved"
	default:
		reviewDecision = ""
	}

	if err := tx.QueryRow(ctx, `
		UPDATE github_items
		SET comment_count = $2,
		    review_decision = CASE
				WHEN $3 <> '' THEN $3
				WHEN review_decision = 'review_required' THEN 'review_required'
				ELSE ''
		    END,
		    synced_at = NOW()
		WHERE id = $1
		RETURNING review_decision`, itemID, commentCount, reviewDecision).Scan(&reviewDecision); err != nil {
		return 0, "", err
	}
	return commentCount, reviewDecision, nil
}

// SetReviewThreadResolved binds commentIDs (when provided) to threadID and marks matching thread comments resolved or unresolved.
func (s *Store) SetReviewThreadResolved(ctx context.Context, threadID string, commentIDs []string, resolved bool) (string, int64, error) {
	trimmed := strings.TrimSpace(threadID)
	if trimmed == "" {
		return "", 0, fmt.Errorf("%w: thread_id is required", ErrInvalidInput)
	}
	ids := make([]string, 0, len(commentIDs))
	for _, cid := range commentIDs {
		if id := strings.TrimSpace(cid); id != "" {
			ids = append(ids, id)
		}
	}
	rows, err := s.pool.Query(ctx, `
		UPDATE github_comments
		SET thread_id = $1,
		    is_resolved = $2,
		    github_updated_at = NOW()
		WHERE thread_id = $1
		   OR (cardinality($3::text[]) > 0 AND id = ANY($3))
		RETURNING item_id`, trimmed, resolved, ids)
	if err != nil {
		return "", 0, err
	}
	defer rows.Close()

	var itemID string
	var updated int64
	for rows.Next() {
		var id string
		if err := rows.Scan(&id); err != nil {
			return "", 0, err
		}
		if itemID == "" {
			itemID = id
		}
		updated++
	}
	return itemID, updated, rows.Err()
}

// RecomputeChecksRollup aggregates check runs and commit statuses into a single PR rollup state and counts.
func RecomputeChecksRollup(runs []GitHubCheckRun) (state string, passed, failed, pending int) {
	for i := range runs {
		conclusion := strings.ToLower(strings.TrimSpace(runs[i].Conclusion))
		status := strings.ToLower(strings.TrimSpace(runs[i].Status))
		switch {
		case isFailedCheck(status, conclusion):
			failed++
		case isPendingCheck(status, conclusion):
			pending++
		case isPassedCheck(status, conclusion):
			passed++
		}
	}
	switch {
	case failed > 0:
		state = "failure"
	case pending > 0:
		state = "pending"
	case passed > 0:
		state = "success"
	default:
		state = ""
	}
	return state, passed, failed, pending
}

func isFailedCheck(status, conclusion string) bool {
	switch conclusion {
	case "failure", "timed_out", "cancelled", "action_required":
		return true
	}
	switch status {
	case "error", "failure":
		return true
	default:
		return false
	}
}

func isPendingCheck(status, conclusion string) bool {
	if conclusion != "" {
		return false
	}
	switch status {
	case "queued", "in_progress", "pending":
		return true
	default:
		return false
	}
}

func isPassedCheck(status, conclusion string) bool {
	switch conclusion {
	case "success", "neutral", "skipped":
		return true
	}
	return conclusion == "" && status == "success"
}

// UpsertGitHubCheckRun stores a check run or commit status and updates rollups on matching PRs.
func (s *Store) UpsertGitHubCheckRun(ctx context.Context, cr GitHubCheckRun) ([]string, error) {
	owner, name, ok := ParseGitHubRepo(cr.RepoFullName)
	if !ok {
		return nil, fmt.Errorf("%w: invalid repo_full_name %q", ErrInvalidInput, cr.RepoFullName)
	}
	full := owner + "/" + name
	headSHA := strings.TrimSpace(cr.HeadSHA)
	sourceKind := strings.ToLower(strings.TrimSpace(cr.SourceKind))
	runName := strings.TrimSpace(cr.Name)
	status := strings.ToLower(strings.TrimSpace(cr.Status))
	if headSHA == "" || runName == "" || status == "" {
		return nil, fmt.Errorf("%w: head_sha, name, and status are required", ErrInvalidInput)
	}
	var id string
	switch sourceKind {
	case "check_run":
		id = strings.TrimSpace(cr.ID)
		if id == "" {
			return nil, fmt.Errorf("%w: check_run id is required", ErrInvalidInput)
		}
	case "commit_status":
		id = cmp.Or(strings.TrimSpace(cr.ID), fmt.Sprintf("%s#status:%s:%s", full, headSHA, runName))
	default:
		return nil, fmt.Errorf("%w: invalid source_kind %q", ErrInvalidInput, cr.SourceKind)
	}
	updatedAt := cr.UpdatedAt
	if updatedAt.IsZero() {
		updatedAt = time.Now().UTC()
	}

	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	var pinnedHeadSHA string
	if err := tx.QueryRow(ctx, `
		INSERT INTO github_check_runs (
			id, repo_full_name, head_sha, source_kind, name, app_name, status,
			conclusion, details_url, summary, started_at, completed_at, updated_at
		) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)
		ON CONFLICT (id) DO UPDATE SET
			name = EXCLUDED.name,
			app_name = EXCLUDED.app_name,
			status = EXCLUDED.status,
			conclusion = EXCLUDED.conclusion,
			details_url = EXCLUDED.details_url,
			summary = EXCLUDED.summary,
			started_at = COALESCE(EXCLUDED.started_at, github_check_runs.started_at),
			completed_at = COALESCE(EXCLUDED.completed_at, github_check_runs.completed_at),
			updated_at = EXCLUDED.updated_at
		RETURNING head_sha`,
		id, full, headSHA, sourceKind, runName, cr.AppName, status,
		strings.ToLower(strings.TrimSpace(cr.Conclusion)), cr.DetailsURL, cr.Summary,
		cr.StartedAt, cr.CompletedAt, updatedAt.UTC()).Scan(&pinnedHeadSHA); err != nil {
		if pgErr, ok := errors.AsType[*pgconn.PgError](err); ok && pgErr.Code == "23503" {
			return nil, ErrNotFound
		}
		return nil, err
	}

	rows, err := tx.Query(ctx, `
		SELECT id
		FROM github_items
		WHERE repo_full_name = $1 AND kind = 'pr' AND head_sha = $2
		ORDER BY id ASC
		FOR UPDATE`, full, pinnedHeadSHA)
	if err != nil {
		return nil, err
	}
	affectedPRIDs, err := scanStrings(rows)
	rows.Close()
	if err != nil {
		return nil, err
	}

	if len(affectedPRIDs) > 0 {
		state, passed, failed, pending, err := recomputeCheckRollupValuesTx(ctx, tx, full, pinnedHeadSHA)
		if err != nil {
			return nil, err
		}
		if _, err := tx.Exec(ctx, `
			UPDATE github_items
			SET checks_state = $2,
			    checks_passed = $3,
			    checks_failed = $4,
			    checks_pending = $5
			WHERE id = ANY($1)`, affectedPRIDs, state, passed, failed, pending); err != nil {
			return nil, err
		}
	}

	if err := tx.Commit(ctx); err != nil {
		return nil, err
	}
	return affectedPRIDs, nil
}

func recomputeCheckRollupValuesTx(ctx context.Context, tx pgx.Tx, repoFullName, headSHA string) (state string, passed, failed, pending int, err error) {
	rows, err := tx.Query(ctx, `
		SELECT status, conclusion
		FROM github_check_runs
		WHERE repo_full_name = $1 AND head_sha = $2`, repoFullName, headSHA)
	if err != nil {
		return "", 0, 0, 0, err
	}
	defer rows.Close()

	var runs []GitHubCheckRun
	for rows.Next() {
		var r GitHubCheckRun
		if err := rows.Scan(&r.Status, &r.Conclusion); err != nil {
			return "", 0, 0, 0, err
		}
		runs = append(runs, r)
	}
	if err := rows.Err(); err != nil {
		return "", 0, 0, 0, err
	}
	state, passed, failed, pending = RecomputeChecksRollup(runs)
	return state, passed, failed, pending, nil
}

func recomputeRepoOpenCountsTx(ctx context.Context, tx pgx.Tx, repoFullName string) (bool, error) {
	var oldIssues, oldPRs int
	if err := tx.QueryRow(ctx, `
		SELECT open_issues_count, open_prs_count
		FROM github_repos
		WHERE full_name = $1
		FOR NO KEY UPDATE`, repoFullName).Scan(&oldIssues, &oldPRs); err != nil {
		if errors.Is(err, pgx.ErrNoRows) {
			return false, nil
		}
		return false, err
	}
	var newIssues, newPRs int
	if err := tx.QueryRow(ctx, `
		SELECT
			count(*) FILTER (WHERE kind = 'issue')::int,
			count(*) FILTER (WHERE kind = 'pr')::int
		FROM github_items
		WHERE repo_full_name = $1
		  AND state IN ('open', 'draft')`, repoFullName).Scan(&newIssues, &newPRs); err != nil {
		return false, err
	}
	if oldIssues == newIssues && oldPRs == newPRs {
		return false, nil
	}
	if _, err := tx.Exec(ctx, `
		UPDATE github_repos
		SET open_issues_count = $2,
		    open_prs_count = $3,
		    updated_at = NOW()
		WHERE full_name = $1`, repoFullName, newIssues, newPRs); err != nil {
		return false, err
	}
	return true, nil
}

// GetGitHubItemDetail loads an item together with its parent repository, ordered comments, and active check runs.
func (s *Store) GetGitHubItemDetail(ctx context.Context, id string) (GitHubItemDetail, error) {
	item, err := s.GetGitHubItem(ctx, id)
	if err != nil {
		return GitHubItemDetail{}, err
	}
	repo, err := s.GetGitHubRepo(ctx, item.RepoFullName)
	if err != nil {
		return GitHubItemDetail{}, err
	}

	commentRows, err := s.pool.Query(ctx, `
		SELECT `+githubCommentSelectColumns+`
		FROM github_comments
		WHERE item_id = $1
		ORDER BY github_created_at ASC, id ASC`, item.ID)
	if err != nil {
		return GitHubItemDetail{}, err
	}
	comments, err := scanGitHubComments(commentRows)
	commentRows.Close()
	if err != nil {
		return GitHubItemDetail{}, err
	}

	checkRuns := []GitHubCheckRun{}
	if item.Kind == "pr" && item.HeadSHA != "" {
		checkRows, err := s.pool.Query(ctx, `
			SELECT `+githubCheckRunSelectColumns+`
			FROM github_check_runs
			WHERE repo_full_name = $1 AND head_sha = $2
			ORDER BY name ASC, id ASC`, item.RepoFullName, item.HeadSHA)
		if err != nil {
			return GitHubItemDetail{}, err
		}
		checkRuns, err = scanGitHubCheckRuns(checkRows)
		checkRows.Close()
		if err != nil {
			return GitHubItemDetail{}, err
		}
	}

	return GitHubItemDetail{
		Item:      item,
		Repo:      repo,
		Comments:  comments,
		CheckRuns: checkRuns,
	}, nil
}

type githubItemsCursor struct {
	openRank  int
	subTotal  int
	updatedAt time.Time
	id        string
}

func encodeGitHubItemsCursor(it *GitHubItem) string {
	openRank := 0
	if isOpenGitHubState(it.State) {
		openRank = 1
	}
	raw := fmt.Sprintf("%d|%d|%s|%s", openRank, it.SubIssuesTotal, it.GitHubUpdatedAt.UTC().Format(time.RFC3339Nano), it.ID)
	return base64.RawURLEncoding.EncodeToString([]byte(raw))
}

func decodeGitHubItemsCursor(encoded string) (githubItemsCursor, error) {
	b, err := base64.RawURLEncoding.DecodeString(strings.TrimSpace(encoded))
	if err != nil {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	rankStr, rest, ok := strings.Cut(string(b), "|")
	if !ok {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	subStr, rest, ok := strings.Cut(rest, "|")
	if !ok {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	tsStr, id, ok := strings.Cut(rest, "|")
	if !ok || id == "" {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	openRank, err := strconv.Atoi(rankStr)
	if err != nil || (openRank != 0 && openRank != 1) {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	subTotal, err := strconv.Atoi(subStr)
	if err != nil {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	updatedAt, err := time.Parse(time.RFC3339Nano, tsStr)
	if err != nil {
		return githubItemsCursor{}, fmt.Errorf("%w: invalid cursor", ErrInvalidInput)
	}
	return githubItemsCursor{
		openRank:  openRank,
		subTotal:  subTotal,
		updatedAt: updatedAt.UTC(),
		id:        id,
	}, nil
}

// ListGitHubItemsPage returns one cursor-paginated slice of filtered GitHub items.
func (s *Store) ListGitHubItemsPage(ctx context.Context, f GitHubItemFilter) ([]GitHubItem, string, error) {
	limit := f.Limit
	if limit <= 0 {
		limit = defaultGitHubItemsPageLimit
	}
	limit = min(limit, maxGitHubItemsPageLimit)

	project, err := resolveProjectName(ctx, s.pool, f.Project)
	if err != nil {
		return nil, "", err
	}

	var conds []string
	var args []any
	addArg := func(v any) string {
		args = append(args, v)
		return fmt.Sprintf("$%d", len(args))
	}

	if owner := strings.TrimSpace(f.Owner); owner != "" {
		conds = append(conds, "lower(i.owner) = lower("+addArg(owner)+")")
	}
	if repo := strings.TrimSpace(f.RepoFullName); repo != "" {
		conds = append(conds, "lower(i.repo_full_name) = lower("+addArg(repo)+")")
	}
	if project != "" {
		p := addArg(project)
		conds = append(conds, fmt.Sprintf(`(i.project = %s OR EXISTS (
			SELECT 1 FROM project_repos pr
			WHERE pr.project = %s AND pr.repo_full_name = i.repo_full_name
		))`, p, p))
	}
	if kind := strings.ToLower(strings.TrimSpace(f.Kind)); kind != "" {
		conds = append(conds, "i.kind = "+addArg(kind))
	}

	state := strings.ToLower(strings.TrimSpace(f.State))
	switch state {
	case "all":
	case "open":
		if f.IncludeRecentClosedPRsSince != nil {
			since := addArg(f.IncludeRecentClosedPRsSince.UTC())
			conds = append(conds, fmt.Sprintf("(i.state IN ('open', 'draft') OR (i.kind = 'pr' AND i.state IN ('closed', 'merged') AND i.github_updated_at >= %s))", since))
		} else {
			conds = append(conds, "i.state IN ('open', 'draft')")
		}
	case "":
		if f.IncludeRecentClosedPRsSince != nil {
			since := addArg(f.IncludeRecentClosedPRsSince.UTC())
			conds = append(conds, fmt.Sprintf("(i.state IN ('open', 'draft') OR (i.kind = 'pr' AND i.state IN ('closed', 'merged') AND i.github_updated_at >= %s))", since))
		}
	default:
		conds = append(conds, "lower(i.state) = "+addArg(state))
	}

	if f.UpdatedAfter != nil {
		conds = append(conds, "i.github_updated_at >= "+addArg(f.UpdatedAfter.UTC()))
	}
	if q := strings.TrimSpace(f.Query); q != "" {
		qp := addArg(q)
		conds = append(conds, fmt.Sprintf(`(
			i.tsv_en @@ websearch_to_tsquery('english', %s)
			OR i.tsv_simple @@ websearch_to_tsquery('simple', %s)
			OR EXISTS (
				SELECT 1 FROM github_comments c
				WHERE c.item_id = i.id
				  AND (
					c.tsv_en @@ websearch_to_tsquery('english', %s)
					OR c.tsv_simple @@ websearch_to_tsquery('simple', %s)
				  )
			)
		)`, qp, qp, qp, qp))
	}
	if strings.TrimSpace(f.Cursor) != "" {
		cur, err := decodeGitHubItemsCursor(f.Cursor)
		if err != nil {
			return nil, "", err
		}
		rp := addArg(cur.openRank)
		sp := addArg(cur.subTotal)
		tp := addArg(cur.updatedAt)
		ip := addArg(cur.id)
		const rankExpr = "(CASE WHEN i.state IN ('open', 'draft') THEN 1 ELSE 0 END)"
		conds = append(conds, fmt.Sprintf(`(
			%s < %s
			OR (%s = %s AND i.sub_issues_total < %s)
			OR (%s = %s AND i.sub_issues_total = %s AND i.github_updated_at < %s)
			OR (%s = %s AND i.sub_issues_total = %s AND i.github_updated_at = %s AND i.id > %s)
		)`, rankExpr, rp, rankExpr, rp, sp, rankExpr, rp, sp, tp, rankExpr, rp, sp, tp, ip))
	}

	var b strings.Builder
	b.WriteString("SELECT ")
	b.WriteString(githubItemQualifiedSelectColumns)
	b.WriteString(" FROM github_items i")
	if len(conds) > 0 {
		b.WriteString(" WHERE ")
		b.WriteString(strings.Join(conds, " AND "))
	}
	limitPlaceholder := addArg(limit + 1)
	fmt.Fprintf(&b, " ORDER BY (CASE WHEN i.state IN ('open', 'draft') THEN 1 ELSE 0 END) DESC, i.sub_issues_total DESC, i.github_updated_at DESC, i.id ASC LIMIT %s", limitPlaceholder)

	rows, err := s.pool.Query(ctx, b.String(), args...)
	if err != nil {
		return nil, "", err
	}
	defer rows.Close()

	items, err := scanGitHubItems(rows)
	if err != nil {
		return nil, "", err
	}
	var nextCursor string
	if len(items) > limit {
		items = items[:limit]
		nextCursor = encodeGitHubItemsCursor(&items[limit-1])
	}
	return items, nextCursor, nil
}

// PruneGitHubLiveData deletes old webhook deliveries and old check runs not referenced by any open or draft PR.
func (s *Store) PruneGitHubLiveData(ctx context.Context, deliveryBefore, checkBefore time.Time) (deliveriesDeleted, checksDeleted int64, err error) {
	tx, err := s.pool.Begin(ctx)
	if err != nil {
		return 0, 0, err
	}
	defer func() { _ = tx.Rollback(ctx) }()

	delTag, err := tx.Exec(ctx, `DELETE FROM github_webhook_deliveries WHERE received_at < $1`, deliveryBefore.UTC())
	if err != nil {
		return 0, 0, err
	}
	chkTag, err := tx.Exec(ctx, `
		DELETE FROM github_check_runs c
		WHERE c.updated_at < $1
		  AND NOT EXISTS (
			SELECT 1 FROM github_items i
			WHERE i.kind = 'pr'
			  AND i.state IN ('open', 'draft')
			  AND i.repo_full_name = c.repo_full_name
			  AND i.head_sha = c.head_sha
		  )`, checkBefore.UTC())
	if err != nil {
		return 0, 0, err
	}
	if err := tx.Commit(ctx); err != nil {
		return 0, 0, err
	}
	return delTag.RowsAffected(), chkTag.RowsAffected(), nil
}

func scanGitHubComments(rows pgx.Rows) ([]GitHubComment, error) {
	out := []GitHubComment{}
	for rows.Next() {
		var c GitHubComment
		if err := rows.Scan(
			&c.ID, &c.ItemID, &c.RepoFullName, &c.CommentKind, &c.GitHubID, &c.ThreadID,
			&c.InReplyToID, &c.AuthorLogin, &c.AuthorAssociation, &c.Body, &c.ReviewState,
			&c.Path, &c.Line, &c.Side, &c.DiffHunk, &c.CommitSHA, &c.IsResolved, &c.URL,
			&c.GitHubCreatedAt, &c.GitHubUpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

func scanGitHubCheckRuns(rows pgx.Rows) ([]GitHubCheckRun, error) {
	out := []GitHubCheckRun{}
	for rows.Next() {
		var cr GitHubCheckRun
		if err := rows.Scan(
			&cr.ID, &cr.RepoFullName, &cr.HeadSHA, &cr.SourceKind, &cr.Name, &cr.AppName, &cr.Status,
			&cr.Conclusion, &cr.DetailsURL, &cr.Summary, &cr.StartedAt, &cr.CompletedAt, &cr.UpdatedAt); err != nil {
			return nil, err
		}
		out = append(out, cr)
	}
	return out, rows.Err()
}
