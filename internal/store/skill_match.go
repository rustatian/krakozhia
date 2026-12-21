package store

import (
	"fmt"
	"path"
	"slices"
	"strings"
)

// MaxReviewSkillLensLen bounds one normalized specialist lens identifier.
const MaxReviewSkillLensLen = 64

// ParseReviewSkillStringList splits a comma-separated string into trimmed non-empty items.
func ParseReviewSkillStringList(raw string) []string {
	out := []string{}
	for item := range strings.SplitSeq(raw, ",") {
		trimmed := strings.TrimSpace(item)
		if trimmed != "" {
			out = append(out, trimmed)
		}
	}
	return out
}

// NormalizeReviewSkillPathPatterns validates, normalizes, deduplicates, and sorts **-aware glob patterns.
func NormalizeReviewSkillPathPatterns(raw []string) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	out := make([]string, 0, len(raw))
	for _, entry := range raw {
		p := strings.TrimSpace(strings.ReplaceAll(entry, "\\", "/"))
		if p == "" {
			return nil, fmt.Errorf("%w: empty skill path pattern", ErrInvalidInput)
		}
		if strings.HasPrefix(p, "/") {
			return nil, fmt.Errorf("%w: skill path pattern %q must be relative", ErrInvalidInput, entry)
		}
		segs := strings.Split(p, "/")
		for _, seg := range segs {
			if seg == "" || seg == "." || seg == ".." {
				return nil, fmt.Errorf("%w: invalid segment %q in skill path pattern %q", ErrInvalidInput, seg, entry)
			}
			if seg == "**" {
				continue
			}
			if _, err := path.Match(seg, "sample"); err != nil {
				return nil, fmt.Errorf("%w: invalid skill path pattern %q: %w", ErrInvalidInput, entry, err)
			}
		}
		out = append(out, p)
	}
	slices.Sort(out)
	return slices.Compact(out), nil
}

// NormalizeReviewSkillLenses validates, lowercases, deduplicates, and sorts review skill lens names.
func NormalizeReviewSkillLenses(raw []string) ([]string, error) {
	if len(raw) == 0 {
		return []string{}, nil
	}
	out := make([]string, 0, len(raw))
	for _, entry := range raw {
		lens := strings.ToLower(strings.TrimSpace(entry))
		if lens == "" {
			return nil, fmt.Errorf("%w: empty skill lens name", ErrInvalidInput)
		}
		if len(lens) > MaxReviewSkillLensLen {
			return nil, fmt.Errorf("%w: skill lens %q exceeds %d bytes", ErrInvalidInput, entry, MaxReviewSkillLensLen)
		}
		for i := range len(lens) {
			ch := lens[i]
			isAlnum := (ch >= 'a' && ch <= 'z') || (ch >= '0' && ch <= '9')
			if i == 0 && !isAlnum {
				return nil, fmt.Errorf("%w: invalid skill lens %q", ErrInvalidInput, entry)
			}
			if !isAlnum && ch != '-' {
				return nil, fmt.Errorf("%w: invalid skill lens %q", ErrInvalidInput, entry)
			}
		}
		out = append(out, lens)
	}
	slices.Sort(out)
	return slices.Compact(out), nil
}

// MatchSkillPathPattern reports whether filePath matches a normalized **-aware glob pattern.
func MatchSkillPathPattern(pattern, filePath string) bool {
	normPath := strings.TrimPrefix(strings.TrimSpace(strings.ReplaceAll(filePath, "\\", "/")), "./")
	if pattern == "" || normPath == "" {
		return false
	}
	patSegs := strings.Split(pattern, "/")
	pathSegs := strings.Split(normPath, "/")
	return matchPathSegments(patSegs, pathSegs)
}

func matchPathSegments(pat, pth []string) bool {
	pi, fi := 0, 0
	starPat, starFile := -1, -1
	for fi < len(pth) {
		switch {
		case pi < len(pat) && pat[pi] == "**":
			starPat = pi
			starFile = fi
			pi++
		case pi < len(pat) && segmentMatch(pat[pi], pth[fi]):
			pi++
			fi++
		case starPat >= 0:
			pi = starPat + 1
			starFile++
			fi = starFile
		default:
			return false
		}
	}
	for pi < len(pat) && pat[pi] == "**" {
		pi++
	}
	return pi == len(pat)
}

func segmentMatch(patSeg, fileSeg string) bool {
	ok, err := path.Match(patSeg, fileSeg)
	return err == nil && ok
}

// ReviewSkillMatchesFilter reports whether sk satisfies path, language, and lens matching rules.
func ReviewSkillMatchesFilter(sk ReviewSkill, filePaths, langs []string, includeAgnostic, agnosticOnly bool, lens string) bool {
	if lens != "" && len(sk.Lenses) > 0 && !slices.Contains(sk.Lenses, lens) {
		return false
	}
	if len(filePaths) > 0 && len(sk.PathPatterns) > 0 {
		for _, fp := range filePaths {
			for _, pat := range sk.PathPatterns {
				if MatchSkillPathPattern(pat, fp) {
					return true
				}
			}
		}
		return false
	}
	if agnosticOnly {
		return len(sk.Languages) == 0
	}
	if len(langs) == 0 {
		return true
	}
	if len(sk.Languages) == 0 {
		return includeAgnostic
	}
	for _, want := range langs {
		if slices.Contains(sk.Languages, want) {
			return true
		}
	}
	return false
}
