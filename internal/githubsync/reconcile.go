package githubsync

import (
	"cmp"
	"context"
	json "encoding/json/v2"
	"errors"
	"fmt"
	"io"
	"net/http"
	"net/url"
	"strings"
	"sync"
	"time"

	"github.com/rustatian/krakozhia/internal/eventbus"
	"github.com/rustatian/krakozhia/internal/secrets"
	"github.com/rustatian/krakozhia/internal/store"
)

const (
	defaultReconcileInterval    = 30 * time.Minute
	defaultReconcileConcurrency = 4
	defaultRESTBaseURL          = "https://api.github.com"
	detailBackfillLookback      = 14 * 24 * time.Hour
	deliveryRetention           = 14 * 24 * time.Hour
	orphanCheckRetention        = 30 * 24 * time.Hour
	maxRESTPages                = 50
	maxRESTBodyBytes            = 8 << 20
)

// LiveStore abstracts live GitHub persistence methods required by App-mode reconciliation.
type LiveStore interface {
	UpsertGitHubInstallation(ctx context.Context, inst store.GitHubInstallation) error
	UpsertGitHubRepoLive(ctx context.Context, repo store.GitHubRepo) error
	UpsertGitHubItemFromWebhook(ctx context.Context, item store.GitHubItem, preserveGraphQLFields bool) (store.UpsertGitHubItemResult, error)
	UpsertGitHubComment(ctx context.Context, c store.GitHubComment) (created bool, commentCount int, reviewDecision string, err error)
	SetReviewThreadResolved(ctx context.Context, threadID string, commentIDs []string, resolved bool) (itemID string, updated int64, err error)
	UpsertGitHubCheckRun(ctx context.Context, cr store.GitHubCheckRun) ([]string, error)
	PruneGitHubLiveData(ctx context.Context, deliveryBefore, checkBefore time.Time) (deliveriesDeleted, checksDeleted int64, err error)
}

var _ LiveStore = (*store.Store)(nil)

const reconcileRepoMetaQuery = `
query($owner: String!, $name: String!) {
  repository(owner: $owner, name: $name) {
    name
    nameWithOwner
    description
    url
    isPrivate
    isArchived
    visibility
    hasDiscussionsEnabled
    pushedAt
    defaultBranchRef { name }
    primaryLanguage { name }
    stargazerCount
    forkCount
    repositoryTopics(first: 20) {
      nodes { topic { name } }
    }
    latestRelease {
      tagName
      publishedAt
      createdAt
    }
    issues(states: [OPEN]) { totalCount }
    pullRequests(states: [OPEN]) { totalCount }
  }
}`

const reconcileOpenPRsQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: [OPEN], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        isDraft
        url
        createdAt
        updatedAt
        closedAt
        mergedAt
        author { login }
        assignees(first: 20) { nodes { login } }
        reviewRequests(first: 20) {
          nodes {
            requestedReviewer {
              ... on User { login }
              ... on Team { slug }
            }
          }
        }
        labels(first: 15) { nodes { name } }
        milestone { title }
        headRefName
        headRefOid
        baseRefName
        baseRefOid
        additions
        deletions
        changedFiles
        mergeable
        mergeStateStatus
        reviewDecision
        comments { totalCount }
      }
    }
  }
}`

const reconcileClosedPRsQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequests(states: [CLOSED, MERGED], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        isDraft
        url
        createdAt
        updatedAt
        closedAt
        mergedAt
        author { login }
        assignees(first: 20) { nodes { login } }
        reviewRequests(first: 20) {
          nodes {
            requestedReviewer {
              ... on User { login }
              ... on Team { slug }
            }
          }
        }
        labels(first: 15) { nodes { name } }
        milestone { title }
        headRefName
        headRefOid
        baseRefName
        baseRefOid
        additions
        deletions
        changedFiles
        mergeable
        mergeStateStatus
        reviewDecision
        comments { totalCount }
      }
    }
  }
}`

const reconcileOpenIssuesQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    issues(states: [OPEN], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        url
        createdAt
        updatedAt
        closedAt
        author { login }
        assignees(first: 20) { nodes { login } }
        issueType { name }
        labels(first: 15) { nodes { name } }
        milestone { title }
        parent { number }
        subIssuesSummary { total completed }
        comments { totalCount }
      }
    }
  }
}`

const reconcileClosedIssuesQuery = `
query($owner: String!, $name: String!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    issues(states: [CLOSED], first: 50, after: $cursor, orderBy: {field: UPDATED_AT, direction: DESC}) {
      pageInfo { hasNextPage endCursor }
      nodes {
        number
        state
        title
        body
        url
        createdAt
        updatedAt
        closedAt
        author { login }
        assignees(first: 20) { nodes { login } }
        issueType { name }
        labels(first: 15) { nodes { name } }
        milestone { title }
        parent { number }
        subIssuesSummary { total completed }
        comments { totalCount }
      }
    }
  }
}`

const reconcilePRReviewThreadsQuery = `
query($owner: String!, $name: String!, $number: Int!, $cursor: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes {
          id
          isResolved
          comments(first: 100) {
            pageInfo { hasNextPage endCursor }
            nodes { databaseId }
          }
        }
      }
    }
  }
}`

const reconcileReviewThreadCommentsQuery = `
query($id: ID!, $cursor: String) {
  node(id: $id) {
    ... on PullRequestReviewThread {
      comments(first: 100, after: $cursor) {
        pageInfo { hasNextPage endCursor }
        nodes { databaseId }
      }
    }
  }
}`

type gqlLiveRepoNode struct {
	Name                  string `json:"name"`
	NameWithOwner         string `json:"nameWithOwner"`
	Description           string `json:"description"`
	URL                   string `json:"url"`
	IsPrivate             bool   `json:"isPrivate"`
	IsArchived            bool   `json:"isArchived"`
	Visibility            string `json:"visibility"`
	HasDiscussionsEnabled bool   `json:"hasDiscussionsEnabled"`
	PushedAt              string `json:"pushedAt"`
	DefaultBranchRef      *struct {
		Name string `json:"name"`
	} `json:"defaultBranchRef"`
	PrimaryLanguage *struct {
		Name string `json:"name"`
	} `json:"primaryLanguage"`
	StargazerCount   int `json:"stargazerCount"`
	ForkCount        int `json:"forkCount"`
	RepositoryTopics struct {
		Nodes []struct {
			Topic *struct {
				Name string `json:"name"`
			} `json:"topic"`
		} `json:"nodes"`
	} `json:"repositoryTopics"`
	LatestRelease *struct {
		TagName     string `json:"tagName"`
		PublishedAt string `json:"publishedAt"`
		CreatedAt   string `json:"createdAt"`
	} `json:"latestRelease"`
	Issues struct {
		TotalCount int `json:"totalCount"`
	} `json:"issues"`
	PullRequests struct {
		TotalCount int `json:"totalCount"`
	} `json:"pullRequests"`
}

type gqlLivePRNode struct {
	Number    int    `json:"number"`
	State     string `json:"state"`
	Title     string `json:"title"`
	Body      string `json:"body"`
	IsDraft   bool   `json:"isDraft"`
	URL       string `json:"url"`
	CreatedAt string `json:"createdAt"`
	UpdatedAt string `json:"updatedAt"`
	ClosedAt  string `json:"closedAt"`
	MergedAt  string `json:"mergedAt"`
	Author    *struct {
		Login string `json:"login"`
	} `json:"author"`
	Assignees struct {
		Nodes []struct {
			Login string `json:"login"`
		} `json:"nodes"`
	} `json:"assignees"`
	ReviewRequests struct {
		Nodes []struct {
			RequestedReviewer *struct {
				Login string `json:"login"`
				Slug  string `json:"slug"`
			} `json:"requestedReviewer"`
		} `json:"nodes"`
	} `json:"reviewRequests"`
	Labels struct {
		Nodes []struct {
			Name string `json:"name"`
		} `json:"nodes"`
	} `json:"labels"`
	Milestone *struct {
		Title string `json:"title"`
	} `json:"milestone"`
	HeadRefName      string `json:"headRefName"`
	HeadRefOid       string `json:"headRefOid"`
	BaseRefName      string `json:"baseRefName"`
	BaseRefOid       string `json:"baseRefOid"`
	Additions        int    `json:"additions"`
	Deletions        int    `json:"deletions"`
	ChangedFiles     int    `json:"changedFiles"`
	Mergeable        string `json:"mergeable"`
	MergeStateStatus string `json:"mergeStateStatus"`
	ReviewDecision   string `json:"reviewDecision"`
	Comments         struct {
		TotalCount int `json:"totalCount"`
	} `json:"comments"`
}

type gqlLiveIssueNode struct {
	Number    int    `json:"number"`
	State     string `json:"state"`
	Title     string `json:"title"`
	Body      string `json:"body"`
	URL       string `json:"url"`
	CreatedAt string `json:"createdAt"`
	UpdatedAt string `json:"updatedAt"`
	ClosedAt  string `json:"closedAt"`
	Author    *struct {
		Login string `json:"login"`
	} `json:"author"`
	Assignees struct {
		Nodes []struct {
			Login string `json:"login"`
		} `json:"nodes"`
	} `json:"assignees"`
	IssueType *struct {
		Name string `json:"name"`
	} `json:"issueType"`
	Labels struct {
		Nodes []struct {
			Name string `json:"name"`
		} `json:"nodes"`
	} `json:"labels"`
	Milestone *struct {
		Title string `json:"title"`
	} `json:"milestone"`
	Parent *struct {
		Number int `json:"number"`
	} `json:"parent"`
	SubIssuesSummary *struct {
		Total     int `json:"total"`
		Completed int `json:"completed"`
	} `json:"subIssuesSummary"`
	Comments struct {
		TotalCount int `json:"totalCount"`
	} `json:"comments"`
}

type gqlLivePRsResp struct {
	Repository *struct {
		PullRequests struct {
			PageInfo gqlPageInfo     `json:"pageInfo"`
			Nodes    []gqlLivePRNode `json:"nodes"`
		} `json:"pullRequests"`
	} `json:"repository"`
}

type gqlLiveIssuesResp struct {
	Repository *struct {
		Issues struct {
			PageInfo gqlPageInfo        `json:"pageInfo"`
			Nodes    []gqlLiveIssueNode `json:"nodes"`
		} `json:"issues"`
	} `json:"repository"`
}

type restIssueCommentJSON struct {
	ID                int64   `json:"id"`
	User              *whUser `json:"user"`
	AuthorAssociation string  `json:"author_association"`
	Body              string  `json:"body"`
	HTMLURL           string  `json:"html_url"`
	CreatedAt         string  `json:"created_at"`
	UpdatedAt         string  `json:"updated_at"`
}

type restReviewJSON struct {
	ID                int64   `json:"id"`
	User              *whUser `json:"user"`
	AuthorAssociation string  `json:"author_association"`
	Body              string  `json:"body"`
	State             string  `json:"state"`
	CommitID          string  `json:"commit_id"`
	HTMLURL           string  `json:"html_url"`
	SubmittedAt       string  `json:"submitted_at"`
}

type restReviewCommentJSON struct {
	ID                int64   `json:"id"`
	InReplyToID       *int64  `json:"in_reply_to_id"`
	User              *whUser `json:"user"`
	AuthorAssociation string  `json:"author_association"`
	Body              string  `json:"body"`
	Path              string  `json:"path"`
	Line              *int    `json:"line"`
	OriginalLine      *int    `json:"original_line"`
	Side              string  `json:"side"`
	DiffHunk          string  `json:"diff_hunk"`
	CommitID          string  `json:"commit_id"`
	HTMLURL           string  `json:"html_url"`
	CreatedAt         string  `json:"created_at"`
	UpdatedAt         string  `json:"updated_at"`
}

type restCheckRunsResp struct {
	CheckRuns []struct {
		ID          int64  `json:"id"`
		Name        string `json:"name"`
		Status      string `json:"status"`
		Conclusion  string `json:"conclusion"`
		DetailsURL  string `json:"details_url"`
		HTMLURL     string `json:"html_url"`
		StartedAt   string `json:"started_at"`
		CompletedAt string `json:"completed_at"`
		App         *struct {
			Name string `json:"name"`
			Slug string `json:"slug"`
		} `json:"app"`
		Output *struct {
			Title   string `json:"title"`
			Summary string `json:"summary"`
		} `json:"output"`
	} `json:"check_runs"`
}

type restStatusResp struct {
	Statuses []struct {
		Context     string `json:"context"`
		State       string `json:"state"`
		Description string `json:"description"`
		TargetURL   string `json:"target_url"`
		CreatedAt   string `json:"created_at"`
		UpdatedAt   string `json:"updated_at"`
	} `json:"statuses"`
}

func (s *Syncer) recordReconcile(result string) {
	if s.onReconcile != nil {
		s.onReconcile(result)
	}
}

type reconcileRepoTask struct {
	installationID int64
	owner          string
	name           string
	fullName       string
	token          string
}

func (s *Syncer) reconcileAll(ctx context.Context) (SyncSummary, error) {
	s.mu.Lock()
	defer s.mu.Unlock()

	var sum SyncSummary
	if s.liveStore == nil {
		err := errors.New("github app reconciler requires a store implementing LiveStore")
		s.recordReconcile("error")
		return sum, err
	}
	if s.parsedRESTBase == nil {
		err := errors.New("invalid github REST base URL")
		s.recordReconcile("error")
		return sum, err
	}

	installations, err := s.appAuth.ListInstallations(ctx)
	if err != nil {
		if ctx.Err() == nil {
			s.recordReconcile("error")
		}
		return sum, err
	}

	now := s.now().UTC()
	closedCutoff := now.Add(-s.closedLookback)
	detailCutoff := now.Add(-detailBackfillLookback)
	syncedRepos := make(map[string]bool)
	var tasks []reconcileRepoTask

	for _, inst := range installations {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		// Skip unauthorized installations before minting tokens or writing any database rows.
		if !s.allowlist.AllowsOwner(inst.AccountLogin) {
			continue
		}
		accountType, ok := normalizeAccountType(inst.AccountType)
		if !ok {
			sum.Errors = append(sum.Errors, fmt.Sprintf("installation %d: unsupported account type %q", inst.ID, inst.AccountType))
			continue
		}
		if err := s.liveStore.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
			ID:           inst.ID,
			AccountLogin: strings.TrimSpace(inst.AccountLogin),
			AccountType:  accountType,
			SuspendedAt:  inst.SuspendedAt,
		}); err != nil {
			sum.Errors = append(sum.Errors, fmt.Sprintf("installation %d: upsert: %v", inst.ID, err))
			continue
		}
		if inst.SuspendedAt != nil {
			continue
		}

		tok, err := s.appAuth.TokenForInstallation(ctx, inst.ID)
		if err != nil {
			if ctx.Err() != nil {
				return sum, ctx.Err()
			}
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: token: %v", inst.AccountLogin, err))
			continue
		}
		repos, err := s.appAuth.ListInstallationRepos(ctx, inst.ID)
		if err != nil {
			if ctx.Err() != nil {
				return sum, ctx.Err()
			}
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: list repos: %v", inst.AccountLogin, err))
			continue
		}
		sum.Owners++
		for _, repo := range repos {
			if ctx.Err() != nil {
				return sum, ctx.Err()
			}
			if !s.allowlist.AllowsRepo(repo.FullName) {
				continue
			}
			key := strings.ToLower(repo.FullName)
			if syncedRepos[key] {
				continue
			}
			syncedRepos[key] = true
			tasks = append(tasks, reconcileRepoTask{
				installationID: inst.ID,
				owner:          repo.Owner,
				name:           repo.Name,
				fullName:       repo.FullName,
				token:          tok,
			})
		}
	}

	if len(tasks) > 0 {
		results := make([]SyncSummary, len(tasks))
		jobs := make(chan int, len(tasks))
		for i := range tasks {
			jobs <- i
		}
		close(jobs)

		workers := min(defaultReconcileConcurrency, len(tasks))
		var wg sync.WaitGroup
		for range workers {
			wg.Go(func() {
				for idx := range jobs {
					if ctx.Err() != nil {
						return
					}
					t := tasks[idx]
					results[idx] = s.reconcileRepo(ctx, t.installationID, t.owner, t.name, t.fullName, t.token, now, closedCutoff, detailCutoff)
				}
			})
		}
		wg.Wait()
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		for _, repoSum := range results {
			sum.ReposScanned += repoSum.ReposScanned
			sum.ItemsUpserted += repoSum.ItemsUpserted
			sum.ItemsChanged += repoSum.ItemsChanged
			sum.Errors = append(sum.Errors, repoSum.Errors...)
		}
	}

	if _, _, err := s.liveStore.PruneGitHubLiveData(ctx, now.Add(-deliveryRetention), now.Add(-orphanCheckRetention)); err != nil {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		sum.Errors = append(sum.Errors, fmt.Sprintf("prune live data: %v", err))
	}

	if s.bus != nil {
		s.bus.Publish(eventbus.Event{
			Topic:           eventbus.TopicGitHub,
			Action:          "reconciled",
			AffectsProjects: true,
			AffectsStats:    true,
			AffectsJobs:     sum.ItemsChanged > 0,
			WakeJobs:        sum.ItemsChanged > 0,
			OccurredAt:      now,
		})
	}
	if len(sum.Errors) == 0 {
		s.recordReconcile("ok")
	} else {
		s.recordReconcile("error")
	}
	return sum, nil
}

func (s *Syncer) reconcileSingleRepo(ctx context.Context, fullName string) (SyncSummary, error) {
	if !s.allowlist.AllowsRepo(fullName) {
		return SyncSummary{}, nil
	}
	s.mu.Lock()
	defer s.mu.Unlock()

	var sum SyncSummary
	if s.liveStore == nil {
		return sum, errors.New("github app reconciler requires a store implementing LiveStore")
	}
	if s.parsedRESTBase == nil {
		return sum, errors.New("invalid github REST base URL")
	}
	owner, name, ok := store.ParseGitHubRepo(fullName)
	if !ok {
		return sum, nil
	}
	installations, err := s.appAuth.ListInstallations(ctx)
	if err != nil {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: %v", owner+"/"+name, err))
		return sum, nil
	}
	var matched *AppInstallation
	for i := range installations {
		if strings.EqualFold(installations[i].AccountLogin, owner) {
			matched = &installations[i]
			break
		}
	}
	if matched == nil {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: no github app installation found for owner %q", owner+"/"+name, owner))
		return sum, nil
	}
	if matched.SuspendedAt != nil {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: github app installation %d for owner %q is suspended", owner+"/"+name, matched.ID, owner))
		return sum, nil
	}
	accountType, ok := normalizeAccountType(matched.AccountType)
	if !ok {
		sum.Errors = append(sum.Errors, fmt.Sprintf("installation %d: unsupported account type %q", matched.ID, matched.AccountType))
		return sum, nil
	}
	if err := s.liveStore.UpsertGitHubInstallation(ctx, store.GitHubInstallation{
		ID:           matched.ID,
		AccountLogin: strings.TrimSpace(matched.AccountLogin),
		AccountType:  accountType,
		SuspendedAt:  matched.SuspendedAt,
	}); err != nil {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		sum.Errors = append(sum.Errors, fmt.Sprintf("installation %d: upsert: %v", matched.ID, err))
		return sum, nil
	}
	tok, err := s.appAuth.TokenForInstallation(ctx, matched.ID)
	if err != nil {
		if ctx.Err() != nil {
			return sum, ctx.Err()
		}
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: token: %v", owner+"/"+name, err))
		return sum, nil
	}
	now := s.now().UTC()
	return s.reconcileRepo(ctx, matched.ID, owner, name, owner+"/"+name, tok, now, now.Add(-s.closedLookback), now.Add(-detailBackfillLookback)), ctx.Err()
}

func (s *Syncer) reconcileRepo(
	ctx context.Context,
	installationID int64,
	owner, name, fullName, token string,
	now, closedCutoff, detailCutoff time.Time,
) SyncSummary {
	var sum SyncSummary
	node, err := s.fetchLiveRepoMeta(ctx, owner, name, token)
	if err != nil {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: %v", fullName, err))
		return sum
	}
	canonicalFull := cmp.Or(strings.TrimSpace(node.NameWithOwner), fullName)
	canonicalOwner, canonicalName, ok := store.ParseGitHubRepo(canonicalFull)
	if !ok {
		canonicalOwner, canonicalName = owner, name
		canonicalFull = owner + "/" + name
	}
	if !s.allowlist.AllowsRepo(canonicalFull) {
		return sum
	}

	if node.IsArchived {
		if existing, getErr := s.store.GetGitHubRepo(ctx, canonicalFull); getErr == nil && !existing.IsArchived {
			existing.IsArchived = true
			if s.liveStore.UpsertGitHubRepoLive(ctx, existing) == nil && s.bus != nil {
				s.bus.Publish(eventbus.Event{
					Topic:           eventbus.TopicGitHub,
					Action:          "repo.updated",
					Project:         existing.Project,
					TargetID:        canonicalFull,
					AffectsProjects: true,
					OccurredAt:      now,
				})
			}
		}
		return sum
	}

	project, err := s.resolveRepoProject(ctx, canonicalFull, canonicalName)
	if err != nil {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: resolve project: %v", canonicalFull, err))
		return sum
	}

	sum.ReposScanned++
	repoRecord := buildLiveRepoRecord(canonicalOwner, canonicalName, canonicalFull, project, installationID, &node, now)
	if err := s.liveStore.UpsertGitHubRepoLive(ctx, repoRecord); err != nil {
		sum.Errors = append(sum.Errors, fmt.Sprintf("%s: upsert repo: %v", canonicalFull, err))
		return sum
	}

	fetched := s.fetchLiveRepoData(ctx, canonicalOwner, canonicalName, canonicalFull, project, node.HasDiscussionsEnabled, closedCutoff, token, now)
	sum.Errors = append(sum.Errors, fetched.errs...)

	writeFailed := false
	if fetched.milestonesComplete {
		if err := s.store.UpsertGitHubMilestones(ctx, canonicalFull, fetched.milestones); err != nil {
			writeFailed = true
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: milestones: %v", canonicalFull, err))
		}
	}

	var backfillItems []store.GitHubItem
	for i := range fetched.items {
		sum.ItemsUpserted++
		res, err := s.liveStore.UpsertGitHubItemFromWebhook(ctx, fetched.items[i], false)
		if err != nil {
			writeFailed = true
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: upsert %s: %v", canonicalFull, fetched.items[i].ID, err))
			continue
		}
		if res.Changed {
			sum.ItemsChanged++
		}
		if shouldBackfillItemDetails(&res.Item, detailCutoff) {
			backfillItems = append(backfillItems, res.Item)
		}
	}

	seenSHAs := make(map[string]bool)
	for i := range backfillItems {
		if ctx.Err() != nil {
			sum.Errors = append(sum.Errors, ctx.Err().Error())
			return sum
		}
		errs := s.backfillItemDetails(ctx, canonicalOwner, canonicalName, canonicalFull, &backfillItems[i], token, now, seenSHAs)
		sum.Errors = append(sum.Errors, errs...)
	}

	if !writeFailed {
		if fetched.openIssuesComplete && fetched.closedIssuesComplete {
			closed, err := s.store.CloseMissingOpenGitHubItems(ctx, canonicalFull, "issue", fetched.openIssueIDs)
			if err != nil {
				writeFailed = true
				sum.Errors = append(sum.Errors, fmt.Sprintf("%s: reconcile open issues: %v", canonicalFull, err))
			} else {
				sum.ItemsChanged += closed
			}
		}
		if fetched.openPRsComplete && fetched.closedPRsComplete {
			closed, err := s.store.CloseMissingOpenGitHubItems(ctx, canonicalFull, "pr", fetched.openPRIDs)
			if err != nil {
				writeFailed = true
				sum.Errors = append(sum.Errors, fmt.Sprintf("%s: reconcile open prs: %v", canonicalFull, err))
			} else {
				sum.ItemsChanged += closed
			}
		}
	}

	if len(sum.Errors) == 0 && !writeFailed {
		repoRecord.SyncHash = computeRepoSyncHash(repoRecord.Description, fetched.milestones, fetched.items)
		if err := s.liveStore.UpsertGitHubRepoLive(ctx, repoRecord); err != nil {
			sum.Errors = append(sum.Errors, fmt.Sprintf("%s: save sync hash: %v", canonicalFull, err))
		}
	}
	return sum
}

func (s *Syncer) resolveRepoProject(ctx context.Context, fullName, repoName string) (string, error) {
	mapped, err := s.store.ListProjectsForRepo(ctx, fullName)
	if err != nil {
		return "", err
	}
	candidate := repoName
	if len(mapped) > 0 && strings.TrimSpace(mapped[0]) != "" {
		candidate = strings.TrimSpace(mapped[0])
	}
	resolved, err := s.store.ResolveProjectAlias(ctx, candidate)
	if err != nil {
		return "", err
	}
	return cmp.Or(strings.TrimSpace(resolved), candidate), nil
}

func (s *Syncer) fetchLiveRepoMeta(ctx context.Context, owner, name, token string) (gqlLiveRepoNode, error) {
	var resp struct {
		Repository *gqlLiveRepoNode `json:"repository"`
	}
	if err := s.doGraphQL(ctx, token, reconcileRepoMetaQuery, map[string]any{"owner": owner, "name": name}, &resp); err != nil {
		return gqlLiveRepoNode{}, err
	}
	if resp.Repository == nil {
		return gqlLiveRepoNode{}, fmt.Errorf("repository %s/%s not found", owner, name)
	}
	return *resp.Repository, nil
}

func buildLiveRepoRecord(owner, name, fullName, project string, installationID int64, node *gqlLiveRepoNode, now time.Time) store.GitHubRepo {
	desc, _ := secrets.Redact(strings.TrimSpace(node.Description))
	var defaultBranch, primaryLang, relTag string
	var relAt *time.Time
	if node.DefaultBranchRef != nil {
		defaultBranch = strings.TrimSpace(node.DefaultBranchRef.Name)
	}
	if node.PrimaryLanguage != nil {
		primaryLang = strings.TrimSpace(node.PrimaryLanguage.Name)
	}
	if node.LatestRelease != nil {
		relTag = strings.TrimSpace(node.LatestRelease.TagName)
		relAt = parseOptionalTime(cmp.Or(node.LatestRelease.PublishedAt, node.LatestRelease.CreatedAt))
	}
	topics := make([]string, 0, len(node.RepositoryTopics.Nodes))
	for _, entry := range node.RepositoryTopics.Nodes {
		if entry.Topic != nil && strings.TrimSpace(entry.Topic.Name) != "" {
			topics = append(topics, strings.TrimSpace(entry.Topic.Name))
		}
	}
	var instPtr *int64
	if installationID > 0 {
		instPtr = new(installationID)
	}
	return store.GitHubRepo{
		FullName:         fullName,
		Owner:            owner,
		Name:             name,
		Project:          project,
		Description:      desc,
		IsPrivate:        node.IsPrivate,
		IsArchived:       node.IsArchived,
		HasDiscussions:   node.HasDiscussionsEnabled,
		PushedAt:         parseOptionalTime(node.PushedAt),
		LastSyncedAt:     new(now),
		InstallationID:   instPtr,
		DefaultBranch:    defaultBranch,
		HTMLURL:          strings.TrimSpace(node.URL),
		Visibility:       strings.ToLower(strings.TrimSpace(node.Visibility)),
		Topics:           topics,
		PrimaryLanguage:  primaryLang,
		StargazersCount:  node.StargazerCount,
		ForksCount:       node.ForkCount,
		LatestReleaseTag: relTag,
		LatestReleaseAt:  relAt,
	}
}

func (s *Syncer) fetchLiveRepoData(
	ctx context.Context,
	owner, name, fullName, project string,
	hasDiscussions bool,
	closedCutoff time.Time,
	token string,
	now time.Time,
) repoFetchResult {
	var res repoFetchResult
	recordErr := func(msg string) {
		if msg != "" {
			res.errs = append(res.errs, msg)
		}
	}

	complete, errMsg := paginateRepoGraphQL(ctx, s, token, repoMilestonesQuery, owner, name, fullName, "milestones",
		func(resp *gqlMilestonesResp) (gqlPageInfo, bool, bool) {
			if resp.Repository == nil {
				return gqlPageInfo{}, false, false
			}
			for _, m := range resp.Repository.Milestones.Nodes {
				res.milestones = append(res.milestones, store.GitHubMilestone{
					RepoFullName: fullName,
					Number:       m.Number,
					Title:        strings.TrimSpace(m.Title),
					Description:  redactAndTruncate(m.Description, maxSummaryRunes),
					State:        strings.ToLower(m.State),
					DueOn:        parseOptionalTime(m.DueOn),
					OpenIssues:   m.OpenIssues.TotalCount,
					ClosedIssues: m.ClosedIssues.TotalCount,
					UpdatedAt:    parseTimeOrNow(m.UpdatedAt, now),
				})
			}
			return resp.Repository.Milestones.PageInfo, true, false
		})
	res.milestonesComplete = complete
	recordErr(errMsg)

	complete, errMsg = paginateRepoGraphQL(ctx, s, token, reconcileOpenPRsQuery, owner, name, fullName, "open prs",
		func(resp *gqlLivePRsResp) (gqlPageInfo, bool, bool) {
			if resp.Repository == nil {
				return gqlPageInfo{}, false, false
			}
			for i := range resp.Repository.PullRequests.Nodes {
				item := livePRNodeToItem(owner, fullName, project, &resp.Repository.PullRequests.Nodes[i], now)
				res.items = append(res.items, item)
				res.openPRIDs = append(res.openPRIDs, item.ID)
			}
			return resp.Repository.PullRequests.PageInfo, true, false
		})
	res.openPRsComplete = complete
	recordErr(errMsg)

	complete, errMsg = paginateRepoGraphQL(ctx, s, token, reconcileClosedPRsQuery, owner, name, fullName, "closed prs",
		func(resp *gqlLivePRsResp) (gqlPageInfo, bool, bool) {
			if resp.Repository == nil {
				return gqlPageInfo{}, false, false
			}
			reachedCutoff := false
			for i := range resp.Repository.PullRequests.Nodes {
				pr := &resp.Repository.PullRequests.Nodes[i]
				if parseTimeOrNow(pr.UpdatedAt, now).Before(closedCutoff) {
					reachedCutoff = true
					break
				}
				res.items = append(res.items, livePRNodeToItem(owner, fullName, project, pr, now))
			}
			return resp.Repository.PullRequests.PageInfo, true, reachedCutoff
		})
	res.closedPRsComplete = complete
	recordErr(errMsg)

	complete, errMsg = paginateRepoGraphQL(ctx, s, token, reconcileOpenIssuesQuery, owner, name, fullName, "open issues",
		func(resp *gqlLiveIssuesResp) (gqlPageInfo, bool, bool) {
			if resp.Repository == nil {
				return gqlPageInfo{}, false, false
			}
			for i := range resp.Repository.Issues.Nodes {
				item := liveIssueNodeToItem(owner, fullName, project, &resp.Repository.Issues.Nodes[i], now)
				res.items = append(res.items, item)
				res.openIssueIDs = append(res.openIssueIDs, item.ID)
			}
			return resp.Repository.Issues.PageInfo, true, false
		})
	res.openIssuesComplete = complete
	recordErr(errMsg)

	complete, errMsg = paginateRepoGraphQL(ctx, s, token, reconcileClosedIssuesQuery, owner, name, fullName, "closed issues",
		func(resp *gqlLiveIssuesResp) (gqlPageInfo, bool, bool) {
			if resp.Repository == nil {
				return gqlPageInfo{}, false, false
			}
			reachedCutoff := false
			for i := range resp.Repository.Issues.Nodes {
				is := &resp.Repository.Issues.Nodes[i]
				if parseTimeOrNow(is.UpdatedAt, now).Before(closedCutoff) {
					reachedCutoff = true
					break
				}
				res.items = append(res.items, liveIssueNodeToItem(owner, fullName, project, is, now))
			}
			return resp.Repository.Issues.PageInfo, true, reachedCutoff
		})
	res.closedIssuesComplete = complete
	recordErr(errMsg)

	if hasDiscussions {
		var discResp struct {
			Repository *struct {
				Discussions struct {
					Nodes []struct {
						Number    int    `json:"number"`
						Title     string `json:"title"`
						Body      string `json:"body"`
						URL       string `json:"url"`
						Closed    bool   `json:"closed"`
						CreatedAt string `json:"createdAt"`
						UpdatedAt string `json:"updatedAt"`
						Category  *struct {
							Name string `json:"name"`
						} `json:"category"`
						Labels struct {
							Nodes []struct {
								Name string `json:"name"`
							} `json:"nodes"`
						} `json:"labels"`
					} `json:"nodes"`
				} `json:"discussions"`
			} `json:"repository"`
		}
		if err := s.doGraphQL(ctx, token, repoDiscussionsQuery, map[string]any{"owner": owner, "name": name}, &discResp); err != nil {
			s.log.Warn("github discussions fetch skipped", "repo", fullName, "err", err)
		} else if discResp.Repository != nil {
			for i := range discResp.Repository.Discussions.Nodes {
				d := &discResp.Repository.Discussions.Nodes[i]
				state := "open"
				if d.Closed {
					state = "closed"
				}
				cat := ""
				if d.Category != nil {
					cat = d.Category.Name
				}
				labels := make([]string, 0, len(d.Labels.Nodes))
				for _, l := range d.Labels.Nodes {
					labels = append(labels, l.Name)
				}
				res.items = append(res.items, sanitizeItem(store.GitHubItem{
					ID:              fmt.Sprintf("%s#discussion:%d", fullName, d.Number),
					RepoFullName:    fullName,
					Owner:           owner,
					Project:         project,
					Kind:            "discussion",
					Number:          d.Number,
					State:           state,
					IssueType:       cat,
					Title:           d.Title,
					Body:            d.Body,
					Labels:          labels,
					URL:             d.URL,
					GitHubCreatedAt: parseTimeOrNow(d.CreatedAt, now),
					GitHubUpdatedAt: parseTimeOrNow(d.UpdatedAt, now),
				}))
			}
		}
	}

	return res
}

func livePRNodeToItem(owner, fullName, project string, pr *gqlLivePRNode, now time.Time) store.GitHubItem {
	state := strings.ToLower(strings.TrimSpace(pr.State))
	if state == "" || state == "open" {
		state = "open"
		if pr.IsDraft {
			state = "draft"
		}
	}
	labels := make([]string, 0, len(pr.Labels.Nodes))
	for _, l := range pr.Labels.Nodes {
		labels = append(labels, l.Name)
	}
	assignees := make([]string, 0, len(pr.Assignees.Nodes))
	for _, a := range pr.Assignees.Nodes {
		if login := strings.TrimSpace(a.Login); login != "" {
			assignees = append(assignees, login)
		}
	}
	reviewers := make([]string, 0, len(pr.ReviewRequests.Nodes))
	for _, rr := range pr.ReviewRequests.Nodes {
		if rr.RequestedReviewer == nil {
			continue
		}
		if name := cmp.Or(strings.TrimSpace(rr.RequestedReviewer.Login), strings.TrimSpace(rr.RequestedReviewer.Slug)); name != "" {
			reviewers = append(reviewers, name)
		}
	}
	var authorLogin, msTitle string
	if pr.Author != nil {
		authorLogin = strings.TrimSpace(pr.Author.Login)
	}
	if pr.Milestone != nil {
		msTitle = strings.TrimSpace(pr.Milestone.Title)
	}
	return sanitizeItem(store.GitHubItem{
		ID:                 fmt.Sprintf("%s#pr:%d", fullName, pr.Number),
		RepoFullName:       fullName,
		Owner:              owner,
		Project:            project,
		Kind:               "pr",
		Number:             pr.Number,
		State:              state,
		Title:              pr.Title,
		Body:               pr.Body,
		Labels:             labels,
		MilestoneTitle:     msTitle,
		URL:                pr.URL,
		GitHubCreatedAt:    parseTimeOrNow(pr.CreatedAt, now),
		GitHubUpdatedAt:    parseTimeOrNow(pr.UpdatedAt, now),
		AuthorLogin:        authorLogin,
		Assignees:          assignees,
		RequestedReviewers: reviewers,
		IsDraft:            state == "draft",
		HeadRef:            strings.TrimSpace(pr.HeadRefName),
		HeadSHA:            strings.TrimSpace(pr.HeadRefOid),
		BaseRef:            strings.TrimSpace(pr.BaseRefName),
		BaseSHA:            strings.TrimSpace(pr.BaseRefOid),
		Additions:          pr.Additions,
		Deletions:          pr.Deletions,
		ChangedFiles:       pr.ChangedFiles,
		MergeableState:     cmp.Or(strings.ToLower(strings.TrimSpace(pr.MergeStateStatus)), strings.ToLower(strings.TrimSpace(pr.Mergeable))),
		ReviewDecision:     strings.ToLower(strings.TrimSpace(pr.ReviewDecision)),
		CommentCount:       pr.Comments.TotalCount,
		ClosedAt:           parseOptionalTime(pr.ClosedAt),
		MergedAt:           parseOptionalTime(pr.MergedAt),
	})
}

func liveIssueNodeToItem(owner, fullName, project string, is *gqlLiveIssueNode, now time.Time) store.GitHubItem {
	labels := make([]string, 0, len(is.Labels.Nodes))
	for _, l := range is.Labels.Nodes {
		labels = append(labels, l.Name)
	}
	assignees := make([]string, 0, len(is.Assignees.Nodes))
	for _, a := range is.Assignees.Nodes {
		if login := strings.TrimSpace(a.Login); login != "" {
			assignees = append(assignees, login)
		}
	}
	var authorLogin, issueType, msTitle string
	if is.Author != nil {
		authorLogin = strings.TrimSpace(is.Author.Login)
	}
	if is.IssueType != nil {
		issueType = is.IssueType.Name
	}
	if is.Milestone != nil {
		msTitle = strings.TrimSpace(is.Milestone.Title)
	}
	var parentNum *int
	if is.Parent != nil && is.Parent.Number > 0 {
		parentNum = new(is.Parent.Number)
	}
	var subTotal, subCompleted int
	if is.SubIssuesSummary != nil {
		subTotal = is.SubIssuesSummary.Total
		subCompleted = is.SubIssuesSummary.Completed
	}
	return sanitizeItem(store.GitHubItem{
		ID:                 fmt.Sprintf("%s#issue:%d", fullName, is.Number),
		RepoFullName:       fullName,
		Owner:              owner,
		Project:            project,
		Kind:               "issue",
		Number:             is.Number,
		State:              strings.ToLower(strings.TrimSpace(is.State)),
		IssueType:          issueType,
		Title:              is.Title,
		Body:               is.Body,
		Labels:             labels,
		MilestoneTitle:     msTitle,
		ParentNumber:       parentNum,
		SubIssuesTotal:     subTotal,
		SubIssuesCompleted: subCompleted,
		URL:                is.URL,
		GitHubCreatedAt:    parseTimeOrNow(is.CreatedAt, now),
		GitHubUpdatedAt:    parseTimeOrNow(is.UpdatedAt, now),
		AuthorLogin:        authorLogin,
		Assignees:          assignees,
		CommentCount:       is.Comments.TotalCount,
		ClosedAt:           parseOptionalTime(is.ClosedAt),
	})
}

func shouldBackfillItemDetails(item *store.GitHubItem, detailCutoff time.Time) bool {
	switch item.Kind {
	case "issue", "pr":
	default:
		return false
	}
	switch strings.ToLower(strings.TrimSpace(item.State)) {
	case "open", "draft":
		return true
	case "closed", "merged":
		return !item.GitHubUpdatedAt.Before(detailCutoff)
	default:
		return false
	}
}

func (s *Syncer) backfillItemDetails(
	ctx context.Context,
	owner, name, fullName string,
	item *store.GitHubItem,
	token string,
	now time.Time,
	seenSHAs map[string]bool,
) []string {
	var errs []string
	repoPath := fmt.Sprintf("%s/repos/%s/%s", s.restBaseURL, url.PathEscape(owner), url.PathEscape(name))

	if err := s.syncIssueComments(ctx, repoPath, fullName, item.ID, item.Number, token, now); err != nil {
		errs = append(errs, fmt.Sprintf("%s#%d comments: %v", fullName, item.Number, err))
	}
	if item.Kind != "pr" {
		return errs
	}
	if err := s.syncPRReviews(ctx, repoPath, fullName, item.ID, item.Number, token, now); err != nil {
		errs = append(errs, fmt.Sprintf("%s#%d reviews: %v", fullName, item.Number, err))
	}
	if err := s.syncPRReviewComments(ctx, repoPath, fullName, item.ID, item.Number, token, now); err != nil {
		errs = append(errs, fmt.Sprintf("%s#%d review comments: %v", fullName, item.Number, err))
	}
	if err := s.syncPRReviewThreads(ctx, owner, name, fullName, item.Number, token); err != nil {
		errs = append(errs, fmt.Sprintf("%s#%d review threads: %v", fullName, item.Number, err))
	}
	if item.HeadSHA == "" || seenSHAs[item.HeadSHA] {
		return errs
	}
	seenSHAs[item.HeadSHA] = true
	if err := s.syncCommitCheckRuns(ctx, repoPath, fullName, item.HeadSHA, token, now); err != nil {
		errs = append(errs, fmt.Sprintf("%s@%s check runs: %v", fullName, item.HeadSHA, err))
	}
	if err := s.syncCommitStatuses(ctx, repoPath, fullName, item.HeadSHA, token, now); err != nil {
		errs = append(errs, fmt.Sprintf("%s@%s statuses: %v", fullName, item.HeadSHA, err))
	}
	return errs
}

func (s *Syncer) syncIssueComments(ctx context.Context, repoPath, fullName, itemID string, number int, token string, now time.Time) error {
	nextURL := fmt.Sprintf("%s/issues/%d/comments?per_page=100", repoPath, number)
	for range maxRESTPages {
		var comments []restIssueCommentJSON
		linkNext, err := s.doRESTGet(ctx, token, nextURL, &comments)
		if err != nil {
			return err
		}
		for i := range comments {
			c := &comments[i]
			if c.ID <= 0 {
				continue
			}
			if _, _, _, err := s.liveStore.UpsertGitHubComment(ctx, store.GitHubComment{
				ID:                fmt.Sprintf("%s#issue:%d", fullName, c.ID),
				ItemID:            itemID,
				RepoFullName:      fullName,
				CommentKind:       "issue",
				GitHubID:          c.ID,
				AuthorLogin:       userLogin(c.User),
				AuthorAssociation: strings.TrimSpace(c.AuthorAssociation),
				Body:              redactAndTruncate(c.Body, maxItemBodyRunes),
				URL:               strings.TrimSpace(c.HTMLURL),
				GitHubCreatedAt:   parseTimeOrNow(c.CreatedAt, now),
				GitHubUpdatedAt:   parseTimeOrNow(c.UpdatedAt, now),
			}); err != nil {
				return err
			}
		}
		if linkNext == "" {
			return nil
		}
		nextURL = linkNext
	}
	return fmt.Errorf("exceeded %d pages", maxRESTPages)
}

func (s *Syncer) syncPRReviews(ctx context.Context, repoPath, fullName, itemID string, number int, token string, now time.Time) error {
	nextURL := fmt.Sprintf("%s/pulls/%d/reviews?per_page=100", repoPath, number)
	for range maxRESTPages {
		var reviews []restReviewJSON
		linkNext, err := s.doRESTGet(ctx, token, nextURL, &reviews)
		if err != nil {
			return err
		}
		for i := range reviews {
			r := &reviews[i]
			if r.ID <= 0 {
				continue
			}
			submittedAt := parseTimeOrNow(r.SubmittedAt, now)
			if _, _, _, err := s.liveStore.UpsertGitHubComment(ctx, store.GitHubComment{
				ID:                fmt.Sprintf("%s#review:%d", fullName, r.ID),
				ItemID:            itemID,
				RepoFullName:      fullName,
				CommentKind:       "review",
				GitHubID:          r.ID,
				AuthorLogin:       userLogin(r.User),
				AuthorAssociation: strings.TrimSpace(r.AuthorAssociation),
				Body:              redactAndTruncate(r.Body, maxItemBodyRunes),
				ReviewState:       strings.ToUpper(strings.TrimSpace(r.State)),
				CommitSHA:         strings.TrimSpace(r.CommitID),
				URL:               strings.TrimSpace(r.HTMLURL),
				GitHubCreatedAt:   submittedAt,
				GitHubUpdatedAt:   submittedAt,
			}); err != nil {
				return err
			}
		}
		if linkNext == "" {
			return nil
		}
		nextURL = linkNext
	}
	return fmt.Errorf("exceeded %d pages", maxRESTPages)
}

func (s *Syncer) syncPRReviewComments(ctx context.Context, repoPath, fullName, itemID string, number int, token string, now time.Time) error {
	nextURL := fmt.Sprintf("%s/pulls/%d/comments?per_page=100", repoPath, number)
	for range maxRESTPages {
		var comments []restReviewCommentJSON
		linkNext, err := s.doRESTGet(ctx, token, nextURL, &comments)
		if err != nil {
			return err
		}
		for i := range comments {
			c := &comments[i]
			if c.ID <= 0 {
				continue
			}
			line := c.Line
			if line == nil {
				line = c.OriginalLine
			}
			diffHunk, _ := secrets.Redact(c.DiffHunk)
			if _, _, _, err := s.liveStore.UpsertGitHubComment(ctx, store.GitHubComment{
				ID:                fmt.Sprintf("%s#review_inline:%d", fullName, c.ID),
				ItemID:            itemID,
				RepoFullName:      fullName,
				CommentKind:       "review_inline",
				GitHubID:          c.ID,
				InReplyToID:       c.InReplyToID,
				AuthorLogin:       userLogin(c.User),
				AuthorAssociation: strings.TrimSpace(c.AuthorAssociation),
				Body:              redactAndTruncate(c.Body, maxItemBodyRunes),
				Path:              strings.TrimSpace(c.Path),
				Line:              line,
				Side:              strings.ToUpper(strings.TrimSpace(c.Side)),
				DiffHunk:          diffHunk,
				CommitSHA:         strings.TrimSpace(c.CommitID),
				URL:               strings.TrimSpace(c.HTMLURL),
				GitHubCreatedAt:   parseTimeOrNow(c.CreatedAt, now),
				GitHubUpdatedAt:   parseTimeOrNow(c.UpdatedAt, now),
			}); err != nil {
				return err
			}
		}
		if linkNext == "" {
			return nil
		}
		nextURL = linkNext
	}
	return fmt.Errorf("exceeded %d pages", maxRESTPages)
}

func (s *Syncer) syncPRReviewThreads(ctx context.Context, owner, name, fullName string, number int, token string) error {
	var cursor any
	for range maxSyncPages {
		var resp struct {
			Repository *struct {
				PullRequest *struct {
					ReviewThreads struct {
						PageInfo gqlPageInfo `json:"pageInfo"`
						Nodes    []struct {
							ID         string `json:"id"`
							IsResolved bool   `json:"isResolved"`
							Comments   struct {
								PageInfo gqlPageInfo `json:"pageInfo"`
								Nodes    []struct {
									DatabaseID int64 `json:"databaseId"`
								} `json:"nodes"`
							} `json:"comments"`
						} `json:"nodes"`
					} `json:"reviewThreads"`
				} `json:"pullRequest"`
			} `json:"repository"`
		}
		vars := map[string]any{"owner": owner, "name": name, "number": number, "cursor": cursor}
		if err := s.doGraphQL(ctx, token, reconcilePRReviewThreadsQuery, vars, &resp); err != nil {
			return err
		}
		if resp.Repository == nil || resp.Repository.PullRequest == nil {
			return nil
		}
		rt := &resp.Repository.PullRequest.ReviewThreads
		for i := range rt.Nodes {
			th := &rt.Nodes[i]
			threadID := strings.TrimSpace(th.ID)
			if threadID == "" {
				continue
			}
			commentIDs := make([]string, 0, len(th.Comments.Nodes))
			for _, c := range th.Comments.Nodes {
				if c.DatabaseID > 0 {
					commentIDs = append(commentIDs, fmt.Sprintf("%s#review_inline:%d", fullName, c.DatabaseID))
				}
			}
			if th.Comments.PageInfo.HasNextPage && th.Comments.PageInfo.EndCursor != "" {
				more, err := s.fetchRemainingReviewThreadCommentIDs(ctx, fullName, threadID, th.Comments.PageInfo.EndCursor, token)
				if err != nil {
					return err
				}
				commentIDs = append(commentIDs, more...)
			}
			if _, _, err := s.liveStore.SetReviewThreadResolved(ctx, threadID, commentIDs, th.IsResolved); err != nil {
				return err
			}
		}
		if !rt.PageInfo.HasNextPage || rt.PageInfo.EndCursor == "" {
			return nil
		}
		cursor = rt.PageInfo.EndCursor
	}
	return fmt.Errorf("exceeded %d pages", maxSyncPages)
}

func (s *Syncer) fetchRemainingReviewThreadCommentIDs(ctx context.Context, fullName, threadID, cursor, token string) ([]string, error) {
	var out []string
	nextCursor := cursor
	for range maxSyncPages {
		var resp struct {
			Node *struct {
				Comments struct {
					PageInfo gqlPageInfo `json:"pageInfo"`
					Nodes    []struct {
						DatabaseID int64 `json:"databaseId"`
					} `json:"nodes"`
				} `json:"comments"`
			} `json:"node"`
		}
		vars := map[string]any{"id": threadID, "cursor": nextCursor}
		if err := s.doGraphQL(ctx, token, reconcileReviewThreadCommentsQuery, vars, &resp); err != nil {
			return nil, err
		}
		if resp.Node == nil {
			return out, nil
		}
		for _, c := range resp.Node.Comments.Nodes {
			if c.DatabaseID > 0 {
				out = append(out, fmt.Sprintf("%s#review_inline:%d", fullName, c.DatabaseID))
			}
		}
		if !resp.Node.Comments.PageInfo.HasNextPage || resp.Node.Comments.PageInfo.EndCursor == "" {
			return out, nil
		}
		nextCursor = resp.Node.Comments.PageInfo.EndCursor
	}
	return nil, fmt.Errorf("review thread %s comments exceeded %d pages", threadID, maxSyncPages)
}

func (s *Syncer) syncCommitCheckRuns(ctx context.Context, repoPath, fullName, headSHA, token string, now time.Time) error {
	nextURL := fmt.Sprintf("%s/commits/%s/check-runs?per_page=100", repoPath, url.PathEscape(headSHA))
	for range maxRESTPages {
		var resp restCheckRunsResp
		linkNext, err := s.doRESTGet(ctx, token, nextURL, &resp)
		if err != nil {
			return err
		}
		for i := range resp.CheckRuns {
			cr := &resp.CheckRuns[i]
			runName := strings.TrimSpace(cr.Name)
			if cr.ID <= 0 || runName == "" {
				continue
			}
			var appName, summary string
			if cr.App != nil {
				appName = cmp.Or(strings.TrimSpace(cr.App.Name), strings.TrimSpace(cr.App.Slug))
			}
			if cr.Output != nil {
				summary = cmp.Or(cr.Output.Summary, cr.Output.Title)
			}
			startedAt := parseOptionalTime(cr.StartedAt)
			completedAt := parseOptionalTime(cr.CompletedAt)
			updatedAt := now
			switch {
			case completedAt != nil:
				updatedAt = *completedAt
			case startedAt != nil:
				updatedAt = *startedAt
			}
			if _, err := s.liveStore.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
				ID:           fmt.Sprintf("%s#check_run:%d", fullName, cr.ID),
				RepoFullName: fullName,
				HeadSHA:      headSHA,
				SourceKind:   "check_run",
				Name:         runName,
				AppName:      appName,
				Status:       cmp.Or(strings.ToLower(strings.TrimSpace(cr.Status)), "queued"),
				Conclusion:   strings.ToLower(strings.TrimSpace(cr.Conclusion)),
				DetailsURL:   cmp.Or(strings.TrimSpace(cr.DetailsURL), strings.TrimSpace(cr.HTMLURL)),
				Summary:      redactAndTruncate(summary, maxSummaryRunes),
				StartedAt:    startedAt,
				CompletedAt:  completedAt,
				UpdatedAt:    updatedAt,
			}); err != nil {
				return err
			}
		}
		if linkNext == "" {
			return nil
		}
		nextURL = linkNext
	}
	return fmt.Errorf("exceeded %d pages", maxRESTPages)
}

func (s *Syncer) syncCommitStatuses(ctx context.Context, repoPath, fullName, headSHA, token string, now time.Time) error {
	nextURL := fmt.Sprintf("%s/commits/%s/status?per_page=100", repoPath, url.PathEscape(headSHA))
	for range maxRESTPages {
		var resp restStatusResp
		linkNext, err := s.doRESTGet(ctx, token, nextURL, &resp)
		if err != nil {
			return err
		}
		for i := range resp.Statuses {
			st := &resp.Statuses[i]
			statusCtx := strings.TrimSpace(st.Context)
			state := strings.ToLower(strings.TrimSpace(st.State))
			if statusCtx == "" || state == "" {
				continue
			}
			if _, err := s.liveStore.UpsertGitHubCheckRun(ctx, store.GitHubCheckRun{
				ID:           fmt.Sprintf("%s#status:%s:%s", fullName, headSHA, statusCtx),
				RepoFullName: fullName,
				HeadSHA:      headSHA,
				SourceKind:   "commit_status",
				Name:         statusCtx,
				Status:       state,
				DetailsURL:   strings.TrimSpace(st.TargetURL),
				Summary:      redactAndTruncate(st.Description, maxSummaryRunes),
				UpdatedAt:    parseTimeOrNow(cmp.Or(st.UpdatedAt, st.CreatedAt), now),
			}); err != nil {
				return err
			}
		}
		if linkNext == "" {
			return nil
		}
		nextURL = linkNext
	}
	return fmt.Errorf("exceeded %d pages", maxRESTPages)
}

func (s *Syncer) doRESTGet(ctx context.Context, token, rawURL string, out any) (string, error) {
	req, err := http.NewRequestWithContext(ctx, http.MethodGet, rawURL, http.NoBody)
	if err != nil {
		return "", err
	}
	req.Header.Set("Authorization", "Bearer "+token)
	req.Header.Set("Accept", githubAcceptHeader)
	req.Header.Set("X-Github-Api-Version", githubAPIVersion)
	req.Header.Set("User-Agent", githubUserAgent)

	resp, err := s.httpClient.Do(req)
	if err != nil {
		return "", err
	}
	defer func() { _ = resp.Body.Close() }()

	if resp.StatusCode < http.StatusOK || resp.StatusCode >= http.StatusMultipleChoices {
		return "", formatGitHubStatusError(resp)
	}
	body, err := io.ReadAll(io.LimitReader(resp.Body, maxRESTBodyBytes+1))
	if err != nil {
		return "", err
	}
	if len(body) > maxRESTBodyBytes {
		return "", fmt.Errorf("github REST response exceeded %d bytes", maxRESTBodyBytes)
	}
	if err := json.Unmarshal(body, out); err != nil {
		return "", fmt.Errorf("decode github REST response: %w", err)
	}
	return parseNextLink(resp.Header.Values("Link"), s.parsedRESTBase)
}
