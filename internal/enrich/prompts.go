package enrich

import (
	"cmp"
	"fmt"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

const (
	docMetaSystemPrompt = `You summarize technical knowledge documents and output one raw JSON object with no extra commentary.
Keys:
- "summary": 1 to 2 concise sentences stating the purpose and main decision or finding.
- "tags": JSON array of up to 8 lowercase hyphenated strings (for example ["go", "postgres"]).
- "possible_supersedes": list of {"index": <number>, "reason": "<short reason>"} ONLY for listed existing documents [1]..[N] that this document clearly replaces or updates. Return [] if none.
- "related_docs": list of {"index": <number>, "reason": "<short reason>"} for up to 5 listed existing documents [1]..[N] that are closely related but not superseded by this document. Return [] if none.`

	docLinksSystemPrompt = `You identify graph links between a knowledge document and listed existing documents in the same project. Output one raw JSON object with no extra commentary.
Keys:
- "possible_supersedes": list of {"index": <number>, "reason": "<short reason>"} ONLY for listed existing documents [1]..[N] that this document clearly replaces or updates. Return [] if none.
- "related_docs": list of {"index": <number>, "reason": "<short reason>"} for up to 5 listed existing documents [1]..[N] that are closely related but not superseded by this document. Return [] if none.`

	chunkPrefixSystemPrompt = `You write a short contextual retrieval prefix for a document section.
Write 1 to 2 short sentences explaining what this section covers within the full document, naming the key system, tool, or decision. Output plain text only.`

	noteMetaSystemPrompt = `You summarize a developer memory note and output one raw JSON object with no extra commentary.
Keys:
- "summary": 1 concise sentence summarizing the fact or rule.
- "tags": JSON array of up to 8 lowercase hyphenated strings (for example ["go", "postgres"]).`

	chatDistillSystemPrompt = `You distill a developer and AI coding conversation into structured Markdown with a metadata header and no extra commentary.
Format:
Title: <short descriptive title, at most 10 words>
Summary: <1 to 2 concise sentences capturing the main decision, fix, or outcome>
Tags: <comma-separated list of up to 8 lowercase hyphenated tags, for example go, postgres>
---
<concise Markdown using these sections (omit empty sections):
## Context and Goal
## Decisions Made
## Changes and Outcomes
## Open Questions>
Skip raw tool noise, retries, and filler. Preserve exact file names, commands, hostnames, flags, and numbers.`

	learningExtractSystemPrompt = `You extract durable user collaboration learnings from a developer and AI coding conversation and output one raw JSON object with no extra commentary.
Output format:
{"learnings": [{"id": "<slug>", "scope": "general|project", "languages": ["<lang>"], "category": "<category>", "trigger": "<trigger>", "applies_to": "<applies_to>", "title": "<title>", "content": "<rule>", "user_quote": "<exact verbatim substring from a User turn>"}]}
Rules:
- Most coding sessions contain NO new collaboration learnings. Return {"learnings": []} when none apply.
- Extract ONLY from "User:" turns. Never extract from "Assistant:" turns, tool outputs, status updates, or automated prompts.
- A learning must be a LONG-LIVED coding style, engineering, review, workflow, or collaboration rule that stays valid across future tasks and releases (for example: "Prefer private named structs over multi-field tuples in Rust" or "Prefer switch case over if-else in Go").
- Extract ONLY when the user explicitly states a standing rule ("always", "never", "remember", "I prefer", "do not") or corrects default assistant behavior in a way that stays true after the current task, PR, and release finish.
- Do NOT extract tasks, follow-up PR instructions, ticket or milestone triage, release holds, feature design or codec/config choices, repo setup steps, session handoffs, or transient provider/error recovery. If a statement expires after one task, PR, or release, OMIT it or label "situational_decision"/"task_requirement" + "single_task_or_pr". Examples to OMIT: replacing gzip/zstd middleware and archiving repos, holding a docs PR until v3.5.0, removing an issue from a milestone, choosing Brotli quality 3 for one plugin, reverting PHP 8.6 in one PR, adding a fix to one Dependabot PR, pausing after one chapter, UI layout for one page, continuing a PR stack overnight, or retrying after a provider outage.
- "trigger": classify honestly as one of "explicit_rule", "behavior_correction", "situational_decision", or "task_requirement".
- "applies_to": classify honestly as "standing_policy" (long-lived rule reusable across future tasks and releases) or "single_task_or_pr" (task, ticket, PR, feature spec, or release-bound instruction).
- "user_quote": copy one exact contiguous verbatim substring directly from a "User:" turn that proves the rule. Do not paraphrase, translate, or insert ellipses.
- "id": concise lowercase hyphenated slug of 2 to 6 words (for example "prefer-named-structs-in-rust").
- "scope": "project" when the rule applies specifically to the current project, or "general" when it applies across multiple projects.
- "languages": lowercase programming language slugs when the rule applies to specific languages (for example ["go"] or ["rust", "c"]), or [] when language-agnostic.
- "category": one of "style", "discussion", "workflow", "engineering", "communication".
- "title": short human-readable title (at most 10 words).
- "content": 1 to 2 short active-voice sentences stating the preference and how to apply it.
- Return at most 3 learnings.`

	learningVerifySystemPrompt = `You are a strict learning verifier and consolidator for a developer knowledge base. Output one raw JSON object with no extra commentary.
Output format:
{"verdict": "KEEP|MERGE|DROP_TACTICAL|DROP_COVERED|DROP_REJECTED", "target_id": "<existing_id_or_empty>", "reason": "<one short sentence>"}
Rules:
- A learning must be a LONG-LIVED coding style, engineering, review, workflow, or collaboration rule that stays valid after the current task, PR, and release finish.
- Base DROP_TACTICAL primarily on the verbatim user_quote (ignore overly general wording in title or content), and also reject any candidate that cites a specific ticket, PR, branch, or release version. Emit DROP_TACTICAL for any task, follow-up PR instruction, ticket or milestone triage, release hold, feature design or codec/config default, temporary dependency exception (even an exception to a global rule), session handoff, provider/error recovery, pause-after-milestone instruction, single-page UI layout request, or single-file refactor.
- Emit DROP_COVERED ONLY when a listed active or promoted learning, or a listed Global Instruction, already states the same actionable rule. Do NOT emit DROP_COVERED if the candidate adds a concrete new boundary, constraint, or distinction not stated in the existing rule.
- Emit DROP_REJECTED when the candidate expresses the same idea as a listed rejected or archived learning.
- Emit MERGE with target_id ONLY when the candidate expresses the same rule as a listed candidate learning. Never emit MERGE for an active, promoted, rejected, or archived learning.
- Emit KEEP ONLY when the candidate is a genuinely novel, long-lived, reusable rule clearly grounded in user_quote.`

	orgRoadmapSystemPrompt = `You synthesize an organization-wide GitHub roadmap and direction map in Markdown for AI coding assistants.
Use these exact sections and omit any section that has no evidence in the input:
## Ecosystem Overview
## Implemented Capabilities
## Planned Features and Active Epics
## Architectural Directions and Extension Points
## Repository Map
Rules:
- Include ONLY facts, repositories, milestones, and tickets explicitly present in the provided input. Never invent technologies, plans, dates, or footers.
- Cite exact ticket references (owner/repo#number) and milestones.
- Separate committed work (active epics, milestones, open pull requests) from backlog proposals and discussions.
- Under Architectural Directions and Extension Points, list ONLY planned capabilities or cross-repo constraints that appear in the provided tickets or discussions.
- Keep the document concise, factual, and under 900 words. Output Markdown only.`

	projectRoadmapSystemPrompt = `You synthesize a project GitHub roadmap and direction map in Markdown for AI coding assistants.
Use these exact sections and omit any section that has no evidence in the input:
## Current Scope
## Planned Features and Epics
## Future Directions and Design Constraints
## Related Repositories and Org Direction
Rules:
- Include ONLY facts, tickets, and plans explicitly present in the provided input. Never invent technologies, plans, dates, or footers.
- Cite exact ticket references (owner/repo#number) and milestones.
- Distinguish committed milestones, epics, and open pull requests from backlog ideas.
- Keep the document concise, factual, and under 700 words. Output Markdown only.`

	briefSystemPrompt = `You maintain a compact project brief in Markdown for AI coding assistants starting a new chat on this project.
Synthesize the project architecture, planned GitHub roadmap and extension points, recent conversation decisions and outcomes, active memory notes, and open questions from the provided input.
Rules:
- Include ONLY facts, tickets, and plans explicitly present in the provided input. Never invent technologies, future plans, dates, word counts, or footers.
- Every input item is prefixed with its [YYYY-MM-DD] date (newest first). When a newer record contradicts an older record on the same topic, treat the newer record as the current truth and drop the superseded decision. Ignore records marked [superseded by ...].
- Cite supporting document revisions inline as [doc_id@revN] for architecture and decision statements when listed in the input.
- Include a Benchmarks section ONLY when benchmark entries are provided (preserve exact numbers and units); otherwise omit it completely without writing "None" or "Not Applicable".
- Keep the brief concise, factual, and under 750 words. Output Markdown only.`
)

func buildChatDistillPrompt(cs store.ChatSession) string {
	return fmt.Sprintf("Project: %s\nAgent: %s\nDate: %s\nWorkspace: %s\nOriginal Title: %s\n\nConversation transcript:\n%s",
		cs.Project, cs.SourceAgent, cs.UpdatedAt.UTC().Format("2006-01-02"), cs.WorkspacePath, cs.Title, truncateRunes(cs.RawExcerpt, 20000))
}

func buildLearningExtractPrompt(cs store.ChatSession) string {
	return fmt.Sprintf("Project: %s\nAgent: %s\nDate: %s\nOriginal Title: %s\n\n## Conversation Transcript\n%s",
		cs.Project, cs.SourceAgent, cs.UpdatedAt.UTC().Format(time.DateOnly), cs.Title, FormatUserFocusedExcerpt(cs.RawExcerpt, 16000))
}

func buildLearningVerifyPrompt(cand *ExtractedLearning, project string, neighbors []store.SimilarLearning, globalMatches []store.MatchedGlobalRule) string {
	scope := cmp.Or(project, "general")
	var b strings.Builder
	fmt.Fprintf(&b, "## Candidate Learning\n- id: %s\n- scope: %s\n", cand.ID, scope)
	if len(cand.Languages) > 0 {
		fmt.Fprintf(&b, "- languages: %s\n", strings.Join(cand.Languages, ", "))
	}
	fmt.Fprintf(&b, "- category: %s\n- title: %s\n- content: %s\n- user_quote: %s\n",
		cand.Category, cand.Title, cand.Content, cand.UserQuote)

	b.WriteString("\n## Closest Existing Learnings\n")
	if len(neighbors) == 0 {
		b.WriteString("- (none)\n")
	} else {
		for _, n := range neighbors {
			nScope := cmp.Or(n.Project, "general")
			langMeta := ""
			if len(n.Languages) > 0 {
				langMeta = ", langs=" + strings.Join(n.Languages, ",")
			}
			fmt.Fprintf(&b, "- %s [status=%s, scope=%s%s, dist=%.3f]: %s - %s\n",
				n.ID, n.Status, nScope, langMeta, n.Distance, strings.TrimSpace(n.Title), truncateRunes(strings.TrimSpace(n.Content), 280))
		}
	}

	b.WriteString("\n## Closest Global Instructions\n")
	if len(globalMatches) == 0 {
		b.WriteString("- (none)\n")
	} else {
		for _, g := range globalMatches {
			fmt.Fprintf(&b, "- %s [section=%s, dist=%.3f]: %s\n", g.ID, g.Section, g.Distance, g.Text)
		}
	}
	return b.String()
}

func buildDocMetaPrompt(doc *store.Document, peers []store.Document) (string, []string) {
	var b strings.Builder
	fmt.Fprintf(&b, "Target document ID: %s\nTitle: %s\nType: %s\n\nExisting documents in project %s:\n",
		doc.ID, doc.Title, doc.DocType, doc.Project)
	seen := map[string]bool{doc.ID: true}
	peerIDs := make([]string, 0, len(peers))
	for _, p := range peers {
		id := strings.TrimSpace(p.ID)
		if id == "" || seen[id] {
			continue
		}
		seen[id] = true
		peerIDs = append(peerIDs, id)
		idx := len(peerIDs)
		if sum := strings.TrimSpace(p.Summary); sum != "" {
			fmt.Fprintf(&b, "- [%d] [%s] (%s): %s - %s\n", idx, p.UpdatedAt.UTC().Format(time.DateOnly), p.DocType, p.Title, truncateRunes(sum, 180))
		} else {
			fmt.Fprintf(&b, "- [%d] [%s] (%s): %s\n", idx, p.UpdatedAt.UTC().Format(time.DateOnly), p.DocType, p.Title)
		}
	}
	if len(peerIDs) == 0 {
		b.WriteString("- (none)\n")
	}
	b.WriteString("\nDocument content:\n")
	b.WriteString(truncateRunes(doc.ContentMD, 12000))
	return b.String(), peerIDs
}

func buildChunkPrefixPrompt(doc store.Document, ch store.Chunk) string {
	return fmt.Sprintf("Document ID: %s\nTitle: %s\nSection: %s\n\nDocument excerpt:\n%s\n\nSection text:\n%s",
		doc.ID, doc.Title, ch.HeadingPath, truncateRunes(doc.ContentMD, 4000), truncateRunes(ch.Content, 4000))
}

func buildNoteMetaPrompt(n store.Note) string {
	return fmt.Sprintf("Note ID: %s\nName: %s\nType: %s\nDescription: %s\n\nContent:\n%s",
		n.ID, n.Name, n.NoteType, n.Description, truncateRunes(n.Content, 6000))
}

func buildBriefPrompt(
	project string,
	now time.Time,
	foundationalDocs []store.Document,
	activityDocs []store.Document,
	superseded map[string]string,
	notes []store.Note,
	benches []store.Benchmark,
	repos []store.GitHubRepo,
	projectRoadmap *store.Document,
	orgRoadmaps []store.Document,
) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Project: %s\nCurrent Date: %s\n", project, now.UTC().Format(time.DateOnly))
	if len(repos) > 0 {
		b.WriteString("\n## Linked GitHub Repositories\n")
		for _, r := range repos {
			fmt.Fprintf(&b, "- %s: %s\n", r.FullName, strings.TrimSpace(r.Description))
		}
	}
	if projectRoadmap != nil && strings.TrimSpace(projectRoadmap.ContentMD) != "" {
		fmt.Fprintf(&b, "\n## Project Roadmap [%s]\n", projectRoadmap.UpdatedAt.UTC().Format(time.DateOnly))
		b.WriteString(truncateRunes(projectRoadmap.ContentMD, 5000))
		b.WriteString("\n")
	}
	for _, orm := range orgRoadmaps {
		if strings.TrimSpace(orm.ContentMD) == "" {
			continue
		}
		fmt.Fprintf(&b, "\n## Organization Direction Map (%s) [%s]\n", orm.Project, orm.UpdatedAt.UTC().Format(time.DateOnly))
		b.WriteString(truncateRunes(orm.ContentMD, 4000))
		b.WriteString("\n")
	}

	writeBriefDocsSection(&b, "Architecture, Specs, Decisions, and Guides (newest first)", foundationalDocs, superseded)
	writeBriefDocsSection(&b, "Recent Chats and Reports (newest first)", activityDocs, superseded)

	b.WriteString("\n## Memory Notes (newest first)\n")
	if len(notes) == 0 {
		b.WriteString("- (none)\n")
	}
	for _, n := range notes {
		text := cmp.Or(n.Summary, n.Description)
		fmt.Fprintf(&b, "- [%s] %s (%s): %s - %s\n",
			n.UpdatedAt.UTC().Format(time.DateOnly), n.ID, n.NoteType, n.Name, text)
	}
	if len(benches) > 0 {
		b.WriteString("\n## Latest Benchmarks\n")
		for _, bm := range benches {
			delta := ""
			if bm.DeltaPct != nil {
				delta = fmt.Sprintf(" (delta %.2f%%)", *bm.DeltaPct)
			}
			fmt.Fprintf(&b, "- [%s] %s/%s: %g %s [%s]%s\n",
				bm.RecordedAt.UTC().Format(time.DateOnly), bm.Suite, bm.Metric, bm.Value, bm.Unit, bm.Status, delta)
		}
	}
	return b.String()
}

func writeBriefDocsSection(b *strings.Builder, heading string, docs []store.Document, superseded map[string]string) {
	fmt.Fprintf(b, "\n## %s\n", heading)
	if len(docs) == 0 {
		b.WriteString("- (none)\n")
		return
	}
	for _, d := range docs {
		text := cmp.Or(d.Summary, d.Title)
		sup := ""
		if newerID, ok := superseded[d.ID]; ok {
			sup = fmt.Sprintf(" [superseded by %s]", newerID)
		}
		fmt.Fprintf(b, "- [%s] %s (%s, rev %d)%s: %s - %s\n",
			d.UpdatedAt.UTC().Format(time.DateOnly), d.ID, d.DocType, d.CurrentRevision, sup, d.Title, text)
	}
}

func buildGitHubItemEmbedText(it store.GitHubItem) string {
	var b strings.Builder
	fmt.Fprintf(&b, "%s #%d (%s, %s): %s\n", it.RepoFullName, it.Number, it.Kind, it.State, it.Title)
	if it.IssueType != "" {
		fmt.Fprintf(&b, "Type: %s\n", it.IssueType)
	}
	if it.MilestoneTitle != "" {
		fmt.Fprintf(&b, "Milestone: %s\n", it.MilestoneTitle)
	}
	if len(it.Labels) > 0 {
		fmt.Fprintf(&b, "Labels: %s\n", strings.Join(it.Labels, ", "))
	}
	if it.Body != "" {
		b.WriteString("\n")
		b.WriteString(truncateRunes(it.Body, 2500))
	}
	return strings.TrimSpace(b.String())
}

func buildOrgRoadmapPrompt(owner string, repos []store.GitHubRepo, milestones []store.GitHubMilestone, items []store.GitHubItem) string {
	var b strings.Builder
	fmt.Fprintf(&b, "GitHub Organization / Owner: %s\n\n## Repositories (%d)\n", owner, len(repos))
	for i, r := range repos {
		if i >= 80 {
			fmt.Fprintf(&b, "- ... and %d more repositories\n", len(repos)-i)
			break
		}
		desc := strings.TrimSpace(r.Description)
		if desc == "" {
			desc = "(no description)"
		}
		fmt.Fprintf(&b, "- %s: %s\n", r.FullName, truncateRunes(desc, 160))
	}
	writeMilestonesSection(&b, milestones)
	writeGitHubItemsSection(&b, items, 15000)
	return b.String()
}

func buildProjectRoadmapPrompt(
	project string,
	repos []store.GitHubRepo,
	milestones []store.GitHubMilestone,
	items []store.GitHubItem,
	orgRoadmaps []store.Document,
) string {
	var b strings.Builder
	fmt.Fprintf(&b, "Project: %s\n\n## Mapped GitHub Repositories\n", project)
	for _, r := range repos {
		fmt.Fprintf(&b, "- %s: %s\n", r.FullName, strings.TrimSpace(r.Description))
	}
	writeMilestonesSection(&b, milestones)
	writeGitHubItemsSection(&b, items, 12000)
	for _, orm := range orgRoadmaps {
		if strings.TrimSpace(orm.ContentMD) == "" {
			continue
		}
		fmt.Fprintf(&b, "\n## Parent Organization Roadmap (%s)\n", orm.Project)
		b.WriteString(truncateRunes(orm.ContentMD, 4000))
		b.WriteString("\n")
	}
	return b.String()
}

func writeMilestonesSection(b *strings.Builder, milestones []store.GitHubMilestone) {
	if len(milestones) == 0 {
		return
	}
	b.WriteString("\n## Milestones\n")
	for i, m := range milestones {
		if i >= 25 {
			break
		}
		due := ""
		if m.DueOn != nil {
			due = " due " + m.DueOn.UTC().Format("2006-01-02")
		}
		fmt.Fprintf(b, "- %s [%s%s] %s (%d open / %d closed): %s\n",
			m.RepoFullName, m.State, due, m.Title, m.OpenIssues, m.ClosedIssues, truncateRunes(strings.TrimSpace(m.Description), 200))
	}
}

func writeGitHubItemsSection(b *strings.Builder, items []store.GitHubItem, charBudget int) {
	b.WriteString("\n## Issues, Pull Requests, and Discussions\n")
	if len(items) == 0 {
		b.WriteString("- (none)\n")
		return
	}
	used := 0
	for _, it := range items {
		var line strings.Builder
		fmt.Fprintf(&line, "- %s#%d [%s/%s", it.RepoFullName, it.Number, it.Kind, it.State)
		if it.IssueType != "" {
			fmt.Fprintf(&line, "/%s", it.IssueType)
		}
		if it.MilestoneTitle != "" {
			fmt.Fprintf(&line, ", milestone:%s", it.MilestoneTitle)
		}
		if it.SubIssuesTotal > 0 {
			fmt.Fprintf(&line, ", sub-issues:%d/%d", it.SubIssuesCompleted, it.SubIssuesTotal)
		}
		if it.ParentNumber != nil {
			fmt.Fprintf(&line, ", parent:#%d", *it.ParentNumber)
		}
		if len(it.Labels) > 0 {
			fmt.Fprintf(&line, ", labels:%s", strings.Join(it.Labels, ","))
		}
		fmt.Fprintf(&line, "] %s", it.Title)
		if body := strings.TrimSpace(it.Body); body != "" {
			snippet := strings.Join(strings.Fields(truncateRunes(body, 280)), " ")
			fmt.Fprintf(&line, " -- %s", snippet)
		}
		line.WriteString("\n")
		entry := line.String()
		if used+len(entry) > charBudget {
			break
		}
		b.WriteString(entry)
		used += len(entry)
	}
}

func truncateRunes(s string, limit int) string {
	if r := []rune(s); len(r) > limit {
		return string(r[:limit])
	}
	return s
}
