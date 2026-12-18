package githubsync

import (
	"cmp"
	"context"
	"encoding/base64"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultRESTBaseURL          = "https://api.github.com"
	maxCompareResponseBytes     = 8 << 20
	maxGitHubCompareFiles       = 300
	maxContentResponseBytes     = 2 << 20
	maxSyncFileFetchConcurrency = 6
	maxStepSummaryCommits       = 10
)

// BranchClientConfig configures the GitHub REST client used to sync review branches.
type BranchClientConfig struct {
	DefaultToken string
	OwnerTokens  map[string]string
	APIBaseURL   string
	HTTPClient   *http.Client
}

// BranchSnapshotRequest specifies the GitHub repository, branch, and previous revision context to sync.
type BranchSnapshotRequest struct {
	RepoFullName       string
	Branch             string
	BaseRef            string
	BaseSHA            string
	PrevHeadSHA        string
	PrevSnapshotOrigin string
	PrevFiles          []store.ReviewFile
}

// BranchSnapshot holds a remote branch diff prepared for Store.SyncReviewRevision.
type BranchSnapshot struct {
	RepoFullName  string
	BaseSHA       string
	HeadSHA       string
	UpToDate      bool
	CommitCount   int
	StepSummaryMD string
	Files         []store.ReviewFileInput
}

// BranchSyncError reports a GitHub branch sync failure along with its HTTP response status.
type BranchSyncError struct {
	StatusCode int
	Message    string
}

func (e *BranchSyncError) Error() string { return e.Message }

// HTTPStatus returns the HTTP response status code for this branch sync error.
func (e *BranchSyncError) HTTPStatus() int { return e.StatusCode }

// BranchClient fetches branch diffs and file blobs from the GitHub REST API.
type BranchClient struct {
	defaultToken string
	ownerTokens  map[string]string
	apiBaseURL   string
	httpClient   *http.Client
}

// NewBranchClient constructs a BranchClient with normalized owner tokens and defaults.
func NewBranchClient(cfg BranchClientConfig) *BranchClient {
	baseURL := strings.TrimRight(strings.TrimSpace(cfg.APIBaseURL), "/")
	if baseURL == "" {
		baseURL = defaultRESTBaseURL
	}
	httpClient := cfg.HTTPClient
	if httpClient == nil {
		httpClient = &http.Client{Timeout: 30 * time.Second}
	}
	tokens := make(map[string]string, len(cfg.OwnerTokens))
	for k, v := range cfg.OwnerTokens {
		if lk := strings.ToLower(strings.TrimSpace(k)); lk != "" && strings.TrimSpace(v) != "" {
			tokens[lk] = strings.TrimSpace(v)
		}
	}
	return &BranchClient{
		defaultToken: strings.TrimSpace(cfg.DefaultToken),
		ownerTokens:  tokens,
		apiBaseURL:   baseURL,
		httpClient:   httpClient,
	}
}

func (c *BranchClient) tokenForOwner(owner string) string {
	return cmp.Or(c.ownerTokens[strings.ToLower(strings.TrimSpace(owner))], c.defaultToken)
}

type ghCommitResp struct {
	SHA    string `json:"sha"`
	Commit struct {
		Message string `json:"message"`
	} `json:"commit"`
}

type ghCompareFile struct {
	SHA              string `json:"sha"`
	Filename         string `json:"filename"`
	PreviousFilename string `json:"previous_filename"`
	Status           string `json:"status"`
	Additions        int    `json:"additions"`
	Deletions        int    `json:"deletions"`
	Patch            string `json:"patch"`
}

type ghCompareResp struct {
	BaseCommit struct {
		SHA string `json:"sha"`
	} `json:"base_commit"`
	MergeBaseCommit struct {
		SHA string `json:"sha"`
	} `json:"merge_base_commit"`
	TotalCommits int             `json:"total_commits"`
	Commits      []ghCommitResp  `json:"commits"`
	Files        []ghCompareFile `json:"files"`
}

type ghContentResp struct {
	Type     string `json:"type"`
	SHA      string `json:"sha"`
	Size     int    `json:"size"`
	Encoding string `json:"encoding"`
	Content  string `json:"content"`
	Target   string `json:"target"`
}

type ghErrorResp struct {
	Message string `json:"message"`
}

// FetchBranchSnapshot resolves the remote branch tip on GitHub, compares it against the base ref,
// reuses unchanged files from the previous revision, and downloads changed file blobs.
func (c *BranchClient) FetchBranchSnapshot(ctx context.Context, req *BranchSnapshotRequest) (*BranchSnapshot, error) {
	if req == nil {
		return nil, &BranchSyncError{StatusCode: http.StatusBadRequest, Message: "sync request is required"}
	}
	repoFullName := store.NormalizeRepoFullName(req.RepoFullName)
	if repoFullName == "" {
		return nil, &BranchSyncError{StatusCode: http.StatusBadRequest, Message: "valid GitHub repository owner/name is required"}
	}
	owner, repo, _ := strings.Cut(repoFullName, "/")

	branch := normalizeGitHubBranchRef(req.Branch)
	if branch == "" {
		return nil, &BranchSyncError{StatusCode: http.StatusBadRequest, Message: "review must have a named branch to sync"}
	}
	baseRef := cmp.Or(normalizeGitHubBranchRef(req.BaseRef), strings.TrimSpace(req.BaseSHA))
	if baseRef == "" {
		return nil, &BranchSyncError{StatusCode: http.StatusBadRequest, Message: "review has no base_ref or base_sha to compare against"}
	}

	token := c.tokenForOwner(owner)
	headCommit, err := c.fetchBranchHead(ctx, owner, repo, branch, token)
	if err != nil {
		return nil, err
	}
	headSHA := strings.TrimSpace(headCommit.SHA)
	if headSHA == "" {
		return nil, &BranchSyncError{StatusCode: http.StatusBadGateway, Message: fmt.Sprintf("GitHub returned an empty commit SHA for branch %q", branch)}
	}

	compare, err := c.fetchCompare(ctx, owner, repo, baseRef, strings.TrimSpace(req.BaseSHA), headSHA, token)
	if err != nil {
		return nil, err
	}

	prevBaseSHA := strings.TrimSpace(req.BaseSHA)
	prevHeadSHA := strings.TrimSpace(req.PrevHeadSHA)
	prevOrigin := strings.TrimSpace(req.PrevSnapshotOrigin)
	mergeBaseSHA := cmp.Or(strings.TrimSpace(compare.MergeBaseCommit.SHA), strings.TrimSpace(compare.BaseCommit.SHA), prevBaseSHA)

	if prevOrigin != store.SnapshotOriginWorkingTree && headSHA == prevHeadSHA && (mergeBaseSHA == "" || mergeBaseSHA == prevBaseSHA) {
		return &BranchSnapshot{
			RepoFullName: repoFullName,
			BaseSHA:      mergeBaseSHA,
			HeadSHA:      headSHA,
			UpToDate:     true,
		}, nil
	}

	if len(compare.Files) == 0 {
		return nil, &BranchSyncError{
			StatusCode: http.StatusBadRequest,
			Message:    fmt.Sprintf("branch %q has no changes ahead of %s", branch, baseRef),
		}
	}
	// GitHub's compare endpoint caps the files array at 300 entries without indicating truncation.
	// See https://docs.github.com/en/rest/commits/commits?apiVersion=2022-11-28#compare-two-commits
	if len(compare.Files) >= maxGitHubCompareFiles {
		return nil, &BranchSyncError{
			StatusCode: http.StatusUnprocessableEntity,
			Message: fmt.Sprintf(
				"GitHub compare returned %d files (API limit %d) and may be truncated; push the complete local snapshot with `krakozhia review push --review <id>` instead",
				len(compare.Files), maxGitHubCompareFiles,
			),
		}
	}

	files, err := c.buildReviewFiles(ctx, owner, repo, mergeBaseSHA, headSHA, prevBaseSHA, prevOrigin, token, compare.Files, req.PrevFiles)
	if err != nil {
		return nil, err
	}

	commitCount, stepSummary := buildSyncStepSummary(branch, prevHeadSHA, headSHA, compare)
	return &BranchSnapshot{
		RepoFullName:  repoFullName,
		BaseSHA:       mergeBaseSHA,
		HeadSHA:       headSHA,
		UpToDate:      false,
		CommitCount:   commitCount,
		StepSummaryMD: stepSummary,
		Files:         files,
	}, nil
}

func (c *BranchClient) fetchBranchHead(ctx context.Context, owner, repo, branch, token string) (ghCommitResp, error) {
	endpoint := fmt.Sprintf("%s/repos/%s/%s/commits/%s",
		c.apiBaseURL, url.PathEscape(owner), url.PathEscape(repo), url.PathEscape(branch))
	var out ghCommitResp
	status, ghMsg, err := c.getJSON(ctx, endpoint, token, maxContentResponseBytes, &out)
	if err == nil {
		return out, nil
	}
	if status == http.StatusNotFound {
		msg := fmt.Sprintf("branch %q not found on %s/%s; push your commits to GitHub first", branch, owner, repo)
		if token == "" {
			msg = fmt.Sprintf("branch %q or repository %s/%s not found on GitHub; push the branch first or configure KRAKOZHIA_GITHUB_TOKEN for private repositories", branch, owner, repo)
		}
		return ghCommitResp{}, &BranchSyncError{StatusCode: http.StatusNotFound, Message: msg}
	}
	return ghCommitResp{}, mapGitHubHTTPError(owner, repo, status, ghMsg, err)
}

func (c *BranchClient) fetchCompare(ctx context.Context, owner, repo, baseRef, fallbackBaseSHA, headSHA, token string) (ghCompareResp, error) {
	compareOnce := func(ref string) (ghCompareResp, int, string, error) {
		endpoint := fmt.Sprintf("%s/repos/%s/%s/compare/%s...%s",
			c.apiBaseURL, url.PathEscape(owner), url.PathEscape(repo),
			url.PathEscape(ref), url.PathEscape(headSHA))
		var out ghCompareResp
		status, ghMsg, err := c.getJSON(ctx, endpoint, token, maxCompareResponseBytes, &out)
		return out, status, ghMsg, err
	}

	out, status, ghMsg, err := compareOnce(baseRef)
	if err != nil && status == http.StatusNotFound && fallbackBaseSHA != "" && fallbackBaseSHA != baseRef {
		out, status, ghMsg, err = compareOnce(fallbackBaseSHA)
	}
	if err == nil {
		return out, nil
	}
	if status == http.StatusNotFound {
		return ghCompareResp{}, &BranchSyncError{
			StatusCode: http.StatusNotFound,
			Message:    fmt.Sprintf("could not compare %s...%s on %s/%s; make sure both refs exist on GitHub", baseRef, ShortSHA(headSHA), owner, repo),
		}
	}
	return ghCompareResp{}, mapGitHubHTTPError(owner, repo, status, ghMsg, err)
}

type pendingFileFetch struct {
	index      int
	path       string
	oldPath    string
	changeType string
	ghFile     ghCompareFile
}

func (c *BranchClient) buildReviewFiles(
	ctx context.Context,
	owner, repo, mergeBaseSHA, headSHA, prevBaseSHA, prevOrigin, token string,
	ghFiles []ghCompareFile,
	prevFiles []store.ReviewFile,
) ([]store.ReviewFileInput, error) {
	prevByPath := make(map[string]*store.ReviewFile, len(prevFiles))
	for i := range prevFiles {
		prevByPath[prevFiles[i].Path] = &prevFiles[i]
	}

	results := make([]store.ReviewFileInput, 0, len(ghFiles))
	changedPaths := make(map[string]struct{}, len(ghFiles))
	var pending []pendingFileFetch
	canReuseBase := prevOrigin != store.SnapshotOriginWorkingTree && mergeBaseSHA != "" && mergeBaseSHA == prevBaseSHA

	for _, gf := range ghFiles {
		changeType, ok := mapGitHubFileStatus(gf.Status)
		if !ok {
			continue
		}
		filePath, err := store.ValidateRelativePath(gf.Filename)
		if err != nil {
			return nil, &BranchSyncError{StatusCode: http.StatusBadGateway, Message: fmt.Sprintf("GitHub returned invalid file path %q", gf.Filename)}
		}
		oldPath := ""
		if changeType == store.FileChangeRenamed && strings.TrimSpace(gf.PreviousFilename) != "" {
			oldPath, err = store.ValidateRelativePath(gf.PreviousFilename)
			if err != nil {
				return nil, &BranchSyncError{StatusCode: http.StatusBadGateway, Message: fmt.Sprintf("GitHub returned invalid previous path %q", gf.PreviousFilename)}
			}
		}

		changedPaths[filePath] = struct{}{}
		rf := store.ReviewFileInput{
			Path:         filePath,
			OldPath:      oldPath,
			ChangeType:   changeType,
			Language:     store.InferReviewLanguage(filePath),
			AddedLines:   gf.Additions,
			DeletedLines: gf.Deletions,
		}

		if canReuseBase {
			if prev, exists := prevByPath[filePath]; exists && canReuseSyncedFile(prev, changeType, oldPath, strings.TrimSpace(gf.SHA)) {
				rf.BeforeContent = prev.BeforeContent
				rf.AfterContent = prev.AfterContent
				rf.BeforeSHA = prev.BeforeSHA
				rf.AfterSHA = prev.AfterSHA
				rf.UnifiedDiff = prev.UnifiedDiff
				rf.OmittedReason = prev.OmittedReason
				results = append(results, rf)
				continue
			}
		}

		if store.IsReviewLockfile(filePath) {
			rf.OmittedReason = "lockfile"
			if changeType == store.FileChangeDeleted {
				rf.BeforeSHA = strings.TrimSpace(gf.SHA)
			} else {
				rf.AfterSHA = strings.TrimSpace(gf.SHA)
			}
			results = append(results, rf)
			continue
		}

		idx := len(results)
		results = append(results, rf)
		pending = append(pending, pendingFileFetch{
			index:      idx,
			path:       filePath,
			oldPath:    oldPath,
			changeType: changeType,
			ghFile:     gf,
		})
	}

	if len(pending) > 0 {
		fetchCtx, cancelFetch := context.WithCancel(ctx)
		defer cancelFetch()

		sem := make(chan struct{}, maxSyncFileFetchConcurrency)
		var wg sync.WaitGroup
		var errMu sync.Mutex
		var firstErr error

		for i := range pending {
			job := &pending[i]
			wg.Go(func() {
				select {
				case sem <- struct{}{}:
				case <-fetchCtx.Done():
					return
				}
				defer func() { <-sem }()

				rf := results[job.index]
				if err := c.populateFileContents(fetchCtx, owner, repo, mergeBaseSHA, headSHA, token, &rf, job); err != nil {
					errMu.Lock()
					if firstErr == nil {
						firstErr = err
						cancelFetch()
					}
					errMu.Unlock()
					return
				}
				results[job.index] = rf
			})
		}
		wg.Wait()
		if firstErr != nil {
			return nil, firstErr
		}
	}

	// Preserve unchanged context reference files attached to the previous revision.
	for i := range prevFiles {
		pf := &prevFiles[i]
		if pf.ChangeType != store.FileChangeContext {
			continue
		}
		if _, covered := changedPaths[pf.Path]; covered {
			continue
		}
		results = append(results, store.ReviewFileInput{
			Path:          pf.Path,
			ChangeType:    store.FileChangeContext,
			Language:      pf.Language,
			AfterContent:  pf.AfterContent,
			AfterSHA:      pf.AfterSHA,
			OmittedReason: pf.OmittedReason,
		})
	}

	return results, nil
}

func (c *BranchClient) populateFileContents(
	ctx context.Context,
	owner, repo, mergeBaseSHA, headSHA, token string,
	rf *store.ReviewFileInput,
	job *pendingFileFetch,
) error {
	var beforeContent, beforeSHA string
	if job.changeType != store.FileChangeAdded {
		oldRefPath := cmp.Or(job.oldPath, job.path)
		content, sha, omitted, err := c.fetchFileAtRef(ctx, owner, repo, oldRefPath, mergeBaseSHA, token)
		if err != nil {
			return err
		}
		beforeSHA = sha
		if omitted != "" {
			rf.BeforeSHA = beforeSHA
			if job.changeType != store.FileChangeDeleted {
				rf.AfterSHA = strings.TrimSpace(job.ghFile.SHA)
			}
			rf.OmittedReason = omitted
			return nil
		}
		beforeContent = content
	}

	var afterContent, afterSHA string
	if job.changeType != store.FileChangeDeleted {
		content, sha, omitted, err := c.fetchFileAtRef(ctx, owner, repo, job.path, headSHA, token)
		if err != nil {
			return err
		}
		afterSHA = cmp.Or(sha, strings.TrimSpace(job.ghFile.SHA))
		if omitted != "" {
			rf.BeforeSHA = beforeSHA
			rf.AfterSHA = afterSHA
			rf.OmittedReason = omitted
			return nil
		}
		afterContent = content
	}

	rf.BeforeContent = beforeContent
	rf.AfterContent = afterContent
	rf.BeforeSHA = beforeSHA
	rf.AfterSHA = afterSHA
	rf.UnifiedDiff = formatGitHubUnifiedDiff(job.path, job.oldPath, job.changeType, job.ghFile.Patch)
	return nil
}

func (c *BranchClient) fetchFileAtRef(ctx context.Context, owner, repo, filePath, ref, token string) (content, sha, omittedReason string, err error) {
	endpoint := fmt.Sprintf("%s/repos/%s/%s/contents/%s?ref=%s",
		c.apiBaseURL, url.PathEscape(owner), url.PathEscape(repo),
		escapePathSegments(filePath), url.QueryEscape(ref))

	var resp ghContentResp
	status, ghMsg, reqErr := c.getJSON(ctx, endpoint, token, maxContentResponseBytes, &resp)
	if reqErr != nil {
		return "", "", "", mapGitHubHTTPError(owner, repo, status, ghMsg, reqErr)
	}

	sha = strings.TrimSpace(resp.SHA)
	switch resp.Type {
	case "submodule":
		return "", sha, "submodule", nil
	case "symlink":
		if resp.Target != "" {
			return resp.Target, sha, "", nil
		}
	case "dir":
		return "", sha, "submodule", nil
	}

	if resp.Size > store.MaxReviewFileBytes {
		return "", sha, "too_large", nil
	}
	if resp.Size == 0 && resp.Content == "" {
		return "", sha, "", nil
	}
	if resp.Encoding != "" && resp.Encoding != "base64" {
		return "", sha, "binary", nil
	}

	decoded, err := base64.StdEncoding.DecodeString(resp.Content)
	if err != nil {
		return "", sha, "", fmt.Errorf("decode GitHub content for %s: %w", filePath, err)
	}
	if len(decoded) > store.MaxReviewFileBytes {
		return "", sha, "too_large", nil
	}
	if store.IsBinaryReviewData(decoded) {
		return "", sha, "binary", nil
	}
	return string(decoded), sha, "", nil
}

func (c *BranchClient) getJSON(ctx context.Context, endpoint, token string, maxBytes int64, dst any) (status int, ghMsg string, err error) {
	httpReq, err := http.NewRequestWithContext(ctx, http.MethodGet, endpoint, http.NoBody)
	if err != nil {
		return 0, "", err
	}
	httpReq.Header.Set("Accept", "application/vnd.github+json")
	httpReq.Header.Set("X-Github-Api-Version", "2022-11-28")
	httpReq.Header.Set("User-Agent", "krakozhia")
	if token != "" {
		httpReq.Header.Set("Authorization", "Bearer "+token)
	}

	resp, err := c.httpClient.Do(httpReq)
	if err != nil {
		return 0, "", err
	}
	defer func() { _ = resp.Body.Close() }()

	body, err := io.ReadAll(io.LimitReader(resp.Body, maxBytes+1))
	if err != nil {
		return resp.StatusCode, "", err
	}
	if int64(len(body)) > maxBytes {
		return resp.StatusCode, "", fmt.Errorf("GitHub response exceeded %d bytes", maxBytes)
	}
	if resp.StatusCode < 200 || resp.StatusCode >= 300 {
		var errBody ghErrorResp
		_ = json.Unmarshal(body, &errBody)
		return resp.StatusCode, strings.TrimSpace(errBody.Message), fmt.Errorf("GitHub API status %d", resp.StatusCode)
	}
	if err := json.Unmarshal(body, dst); err != nil {
		return resp.StatusCode, "", fmt.Errorf("decode GitHub JSON: %w", err)
	}
	return resp.StatusCode, "", nil
}

func mapGitHubHTTPError(owner, repo string, status int, ghMsg string, err error) error {
	if errors.Is(err, context.Canceled) || errors.Is(err, context.DeadlineExceeded) {
		return err
	}
	switch status {
	case http.StatusUnauthorized, http.StatusForbidden:
		return &BranchSyncError{
			StatusCode: http.StatusBadGateway,
			Message:    fmt.Sprintf("GitHub denied access to %s/%s (make sure KRAKOZHIA_GITHUB_TOKEN has read-only Contents permission)", owner, repo),
		}
	case http.StatusNotFound:
		return &BranchSyncError{
			StatusCode: http.StatusNotFound,
			Message:    fmt.Sprintf("GitHub resource not found in %s/%s: %s", owner, repo, cmp.Or(ghMsg, "not found")),
		}
	case http.StatusUnprocessableEntity:
		return &BranchSyncError{
			StatusCode: http.StatusBadRequest,
			Message:    fmt.Sprintf("GitHub rejected branch comparison for %s/%s: %s", owner, repo, cmp.Or(ghMsg, err.Error())),
		}
	default:
		detail := cmp.Or(ghMsg, err.Error())
		return &BranchSyncError{
			StatusCode: http.StatusBadGateway,
			Message:    fmt.Sprintf("GitHub branch sync failed for %s/%s: %s", owner, repo, detail),
		}
	}
}

func normalizeGitHubBranchRef(raw string) string {
	clean := strings.TrimSpace(raw)
	clean = strings.TrimPrefix(clean, "refs/remotes/origin/")
	clean = strings.TrimPrefix(clean, "origin/")
	clean = strings.TrimPrefix(clean, "refs/heads/")
	if clean == "" || clean == "HEAD" || strings.HasPrefix(clean, "/") || strings.HasSuffix(clean, "/") || strings.Contains(clean, "..") {
		return ""
	}
	for i := range len(clean) {
		ch := clean[i]
		if ch <= 0x20 || ch == 0x7f || ch == '?' || ch == '#' || ch == '\\' {
			return ""
		}
	}
	return clean
}

func escapePathSegments(relPath string) string {
	var b strings.Builder
	first := true
	for seg := range strings.SplitSeq(relPath, "/") {
		if !first {
			b.WriteByte('/')
		}
		first = false
		b.WriteString(url.PathEscape(seg))
	}
	return b.String()
}

func mapGitHubFileStatus(status string) (string, bool) {
	switch status {
	case "added", "copied":
		return store.FileChangeAdded, true
	case "removed":
		return store.FileChangeDeleted, true
	case "renamed":
		return store.FileChangeRenamed, true
	case "modified", "changed":
		return store.FileChangeModified, true
	default:
		return "", false
	}
}

func canReuseSyncedFile(prev *store.ReviewFile, changeType, oldPath, compareSHA string) bool {
	if prev.ChangeType != changeType || prev.OldPath != oldPath || compareSHA == "" {
		return false
	}
	if changeType == store.FileChangeDeleted {
		return prev.BeforeSHA == compareSHA && prev.AfterSHA == ""
	}
	return prev.AfterSHA == compareSHA
}

func formatGitHubUnifiedDiff(filePath, oldPath, changeType, patch string) string {
	cleanPatch := strings.TrimSpace(patch)
	if cleanPatch == "" {
		return ""
	}
	oldHeader := "a/" + cmp.Or(oldPath, filePath)
	newHeader := "b/" + filePath
	switch changeType {
	case store.FileChangeAdded:
		oldHeader = "/dev/null"
	case store.FileChangeDeleted:
		newHeader = "/dev/null"
	}
	return fmt.Sprintf("--- %s\n+++ %s\n%s\n", oldHeader, newHeader, cleanPatch)
}

func buildSyncStepSummary(branch, prevHeadSHA, headSHA string, compare ghCompareResp) (int, string) {
	commits := compare.Commits
	foundPrev := false
	if prevHeadSHA != "" {
		for i, c := range compare.Commits {
			if c.SHA == prevHeadSHA {
				commits = compare.Commits[i+1:]
				foundPrev = true
				break
			}
		}
	}
	commitCount := len(commits)
	if !foundPrev && compare.TotalCommits > commitCount {
		commitCount = compare.TotalCommits
	}

	var b strings.Builder
	noun := "commits"
	if commitCount == 1 {
		noun = "commit"
	}
	if prevHeadSHA != "" {
		fmt.Fprintf(&b, "Synced from branch `%s` (`%s` -> `%s`, %d %s).",
			branch, ShortSHA(prevHeadSHA), ShortSHA(headSHA), commitCount, noun)
	} else {
		fmt.Fprintf(&b, "Synced from branch `%s` (`%s`, %d %s).",
			branch, ShortSHA(headSHA), commitCount, noun)
	}

	if len(commits) > 0 {
		b.WriteString("\n\n")
		limit := min(len(commits), maxStepSummaryCommits)
		for i := range limit {
			c := commits[i]
			subject, _, _ := strings.Cut(strings.TrimSpace(c.Commit.Message), "\n")
			if subject == "" {
				subject = "(no commit message)"
			}
			fmt.Fprintf(&b, "- `%s` %s\n", ShortSHA(c.SHA), subject)
		}
		if len(commits) > limit {
			fmt.Fprintf(&b, "- ... and %d more commits\n", len(commits)-limit)
		}
	}
	return commitCount, strings.TrimSpace(b.String())
}

// ShortSHA returns up to the first 7 hex characters of a Git SHA.
func ShortSHA(sha string) string {
	clean := strings.TrimSpace(sha)
	if len(clean) > 7 {
		return clean[:7]
	}
	return clean
}
