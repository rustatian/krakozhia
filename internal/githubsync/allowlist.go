package githubsync

import (
	"errors"
	"fmt"
	"maps"
	"slices"
	"strings"

	"github.com/rustatian/krakozhia/internal/store"
)

// Allowlist restricts GitHub webhook ingestion and reconciliation to configured owners and optional per-owner repos.
type Allowlist struct {
	owners       map[string]struct{}
	reposByOwner map[string]map[string]struct{}
	ownerList    []string
	repoList     []string
}

// ParseAllowlist parses comma-separated owner and owner/repo CSV lists into a normalized case-insensitive Allowlist.
// When requireOwners is true, an empty owner list returns an error.
// When an owner has explicit entries in reposCSV, AllowsRepo restricts that owner to those entries;
// allowlisted owners without entries in reposCSV allow all of their repositories.
func ParseAllowlist(ownersCSV, reposCSV string, requireOwners bool) (Allowlist, error) {
	owners := make(map[string]struct{})
	for _, raw := range ParseOwners(ownersCSV) {
		owners[strings.ToLower(raw)] = struct{}{}
	}
	if requireOwners && len(owners) == 0 {
		return Allowlist{}, errors.New("github allowlist requires at least one allowed owner")
	}

	reposByOwner := make(map[string]map[string]struct{})
	allRepos := make(map[string]struct{})
	for part := range strings.SplitSeq(reposCSV, ",") {
		trimmed := strings.TrimSpace(part)
		if trimmed == "" {
			continue
		}
		owner, name, ok := store.ParseGitHubRepo(trimmed)
		if !ok {
			return Allowlist{}, fmt.Errorf("invalid allowed repo %q: expected owner/repo", trimmed)
		}
		ownerKey := strings.ToLower(owner)
		repoKey := ownerKey + "/" + strings.ToLower(name)
		allRepos[repoKey] = struct{}{}
		bucket, exists := reposByOwner[ownerKey]
		if !exists {
			bucket = make(map[string]struct{})
			reposByOwner[ownerKey] = bucket
		}
		bucket[repoKey] = struct{}{}
	}

	return Allowlist{
		owners:       owners,
		reposByOwner: reposByOwner,
		ownerList:    slices.Sorted(maps.Keys(owners)),
		repoList:     slices.Sorted(maps.Keys(allRepos)),
	}, nil
}

// Empty reports whether the allowlist permits no owners.
func (a Allowlist) Empty() bool {
	return len(a.owners) == 0
}

// AllowsOwner reports whether owner is in the allowlist using case-insensitive matching.
func (a Allowlist) AllowsOwner(owner string) bool {
	key := strings.ToLower(strings.TrimSpace(owner))
	if key == "" {
		return false
	}
	_, ok := a.owners[key]
	return ok
}

// AllowsRepo reports whether fullName ("owner/repo") is permitted by the allowlist.
// The owner must be allowlisted; if that owner has explicit entries in reposCSV, fullName must match one of them.
func (a Allowlist) AllowsRepo(fullName string) bool {
	owner, name, ok := store.ParseGitHubRepo(fullName)
	if !ok {
		return false
	}
	ownerKey := strings.ToLower(owner)
	if _, allowed := a.owners[ownerKey]; !allowed {
		return false
	}
	restricted, hasRestriction := a.reposByOwner[ownerKey]
	if !hasRestriction {
		return true
	}
	_, allowed := restricted[ownerKey+"/"+strings.ToLower(name)]
	return allowed
}

// Owners returns a sorted copy of normalized lowercase allowed owner logins.
func (a Allowlist) Owners() []string {
	return slices.Clone(a.ownerList)
}

// Repos returns a sorted copy of normalized lowercase owner/repo entries.
func (a Allowlist) Repos() []string {
	return slices.Clone(a.repoList)
}
