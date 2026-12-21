package enrich

import (
	"cmp"
	"fmt"
	"strings"
	"time"

	"github.com/rustatian/krakozhia/internal/store"
)

// PromptSpec describes one read-only enrichment system prompt for OpsService.GetPrompts.
type PromptSpec struct {
	ID          string
	Title       string
	Description string
	BodyMD      string
}

// PromptSpecs returns the enrichment system prompts in display order.
func PromptSpecs() []PromptSpec {
	return []PromptSpec{
		{
			ID:          "enrich-doc-meta",
			Title:       "Document Metadata Summarizer",
			Description: "Generates summaries, tags, possible superseding relationships, and related documents.",
			BodyMD:      docMetaSystemPrompt,
		},
		{
			ID:          "enrich-note-meta",
			Title:       "Note Metadata Summarizer",
			Description: "Generates concise summary and tags for stored developer notes.",
			BodyMD:      noteMetaSystemPrompt,
		},
		{
			ID:          "enrich-learning-extract",
			Title:       "Collaboration Learning Extractor",
			Description: "Extracts durable user collaboration rules from chat transcripts while routing workspace facts to notes.",
			BodyMD:      learningExtractSystemPrompt,
		},
		{
			ID:          "enrich-learning-verify",
			Title:       "Learning Verifier and Consolidator",
			Description: "Verifies candidate learnings against existing active, promoted, rejected, and archived rules.",
			BodyMD:      learningVerifySystemPrompt,
		},
	}
}

const (
	docMetaSystemPrompt = `You summarize technical knowledge documents and output one raw JSON object with no extra commentary.
Keys:
- "summary": 1 to 2 concise sentences stating the purpose and main decision or finding.
- "tags": JSON array of up to 8 lowercase hyphenated strings (for example ["go", "postgres"]).
- "possible_supersedes": list of {"index": <number>, "reason": "<short reason>"} ONLY for listed existing documents [1]..[N] that this document clearly replaces or updates. Return [] if none.
- "related_docs": list of {"index": <number>, "reason": "<short reason>"} for up to 5 listed existing documents [1]..[N] that are closely related but not superseded by this document. Return [] if none.`

	noteMetaSystemPrompt = `You summarize a developer memory note and output one raw JSON object with no extra commentary.
Keys:
- "summary": 1 concise sentence summarizing the fact or rule.
- "tags": JSON array of up to 8 lowercase hyphenated strings (for example ["go", "postgres"]).`

	learningExtractSystemPrompt = `You extract durable user collaboration learnings from a developer and AI coding conversation and output one raw JSON object with no extra commentary.
Output format:
{"learnings": [{"id": "<slug>", "scope": "general|project", "languages": ["<lang>"], "category": "<category>", "trigger": "<trigger>", "applies_to": "<applies_to>", "title": "<title>", "content": "<rule>", "user_quote": "<exact verbatim substring from a User turn>"}]}
Rules:
- Most coding sessions contain NO new collaboration learnings. Return {"learnings": []} when none apply.
- Extract ONLY from "User:" turns. Never extract from "Assistant:" turns, tool outputs, status updates, or automated prompts.
- A learning must be a LONG-LIVED coding style, engineering, review, workflow, or collaboration procedure with an explicit trigger cue ("when X, do Y") that stays valid across future tasks and releases (for example: "When writing Rust multi-field results, prefer private named structs over tuples" or "When dispatching Go drivers, prefer switch case over if-else").
- Separate workspace or operational facts from learnings: stable repository paths, ports, IP addresses, cluster names, versions, host layouts, or active deployment state belong in memory notes, not learnings. Omit facts even when stated as standing context.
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
- "content": 1 to 2 short active-voice sentences stating the trigger cue and exact procedure in ASD-STE100 Simplified Technical English without em-dashes or en-dashes.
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
)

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
		for i := range neighbors {
			n := &neighbors[i]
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
	peerIDs := make([]string, 0, len(peers))
	for i := range peers {
		p := &peers[i]
		if p.ID == doc.ID {
			continue
		}
		peerIDs = append(peerIDs, p.ID)
		fmt.Fprintf(&b, "- [%d] [%s] (%s): %s", len(peerIDs), p.UpdatedAt.UTC().Format(time.DateOnly), p.DocType, p.Title)
		if sum := strings.TrimSpace(p.Summary); sum != "" {
			fmt.Fprintf(&b, " - %s", truncateRunes(sum, 180))
		}
		b.WriteByte('\n')
	}
	if len(peerIDs) == 0 {
		b.WriteString("- (none)\n")
	}
	b.WriteString("\nDocument content:\n")
	b.WriteString(truncateRunes(doc.ContentMD, 12000))
	return b.String(), peerIDs
}

func buildNoteMetaPrompt(n store.Note) string {
	return fmt.Sprintf("Note ID: %s\nName: %s\nType: %s\nDescription: %s\n\nContent:\n%s",
		n.ID, n.Name, n.NoteType, n.Description, truncateRunes(n.Content, 6000))
}

func truncateRunes(s string, limit int) string {
	if r := []rune(s); len(r) > limit {
		return string(r[:limit])
	}
	return s
}
