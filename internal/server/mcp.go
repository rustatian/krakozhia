package server

import (
	"cmp"
	"context"
	"strings"

	"github.com/modelcontextprotocol/go-sdk/mcp"

	"github.com/rustatian/krakozhia/internal/store"
)

type mcpFindRelatedInput struct {
	Kind  string `json:"kind,omitempty" jsonschema:"Record kind: doc (default), note, github, learning, or resource"`
	ID    string `json:"id" jsonschema:"Record ID (for example krakozhia/design-spec or owner/repo#issue:12)"`
	Depth int    `json:"depth,omitzero" jsonschema:"Graph traversal depth from 1 to 4 (default 2)"`
	Limit int    `json:"limit,omitzero" jsonschema:"Maximum semantic nearest neighbors to return (default 5)"`
}

type mcpSearchInput struct {
	Query      string `json:"query" jsonschema:"Search query text"`
	Kind       string `json:"kind,omitempty" jsonschema:"Filter by record kind: doc, note, github, resource, or learning (omitting kind searches docs, notes, GitHub items, and resources; pass kind=learning to search active learnings)"`
	Project    string `json:"project,omitempty" jsonschema:"Filter to one project or GitHub owner name"`
	Type       string `json:"type,omitempty" jsonschema:"Filter by document, note, learning category, GitHub item type (issue, pr, discussion), or resource"`
	Tag        string `json:"tag,omitempty" jsonschema:"Filter by derived tag, learning language, resource language or topic, or GitHub label"`
	State      string `json:"state,omitempty" jsonschema:"Filter GitHub items by state (open, closed, merged, draft)"`
	Limit      int    `json:"limit,omitzero" jsonschema:"Maximum results to return (default 10)"`
	DedupeDocs bool   `json:"dedupe_docs,omitzero" jsonschema:"Keep only the highest-ranked chunk per document"`
	Rerank     *bool  `json:"rerank,omitempty" jsonschema:"Rerank top candidates with the cross-encoder (default true)"`
}

type mcpGetDocInput struct {
	ID       string `json:"id" jsonschema:"Document ID (<project>/<name>) or section ID (<project>/<name>#<index>)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision number; 0 returns the current revision"`
}

type mcpListDocsInput struct {
	Project string `json:"project,omitempty" jsonschema:"Optional project filter"`
	DocType string `json:"doc_type,omitempty" jsonschema:"Optional document type filter (roadmap, chat, spec, plan, report)"`
	Limit   int    `json:"limit,omitzero" jsonschema:"Maximum documents to list (default 50)"`
}

type mcpListDocsOutput struct {
	Documents []store.Document `json:"documents"`
}

type mcpSaveNoteOutput struct {
	ID string `json:"id"`
}

type mcpGetNoteInput struct {
	ID string `json:"id" jsonschema:"Note ID (<project>/<file-stem>)"`
}

type mcpRecordBenchmarkInput struct {
	Project     string   `json:"project" jsonschema:"Project name"`
	Suite       string   `json:"suite" jsonschema:"Benchmark suite name"`
	Metric      string   `json:"metric" jsonschema:"Metric name"`
	Value       float64  `json:"value" jsonschema:"Measured numeric value"`
	Unit        string   `json:"unit" jsonschema:"Measurement unit (for example ms, req/s, GiB)"`
	BaselineID  *int64   `json:"baseline_id,omitempty" jsonschema:"Optional baseline benchmark row ID for automatic delta calculation"`
	DeltaPct    *float64 `json:"delta_pct,omitempty" jsonschema:"Optional percent change from baseline"`
	GitCommit   string   `json:"git_commit,omitempty" jsonschema:"Git commit SHA"`
	Branch      string   `json:"branch,omitempty" jsonschema:"Git branch name"`
	Environment string   `json:"environment,omitempty" jsonschema:"Host or cluster environment name"`
	Status      string   `json:"status,omitempty" jsonschema:"One of baseline, kept, reverted, or info"`
	Notes       string   `json:"notes,omitempty" jsonschema:"Short context for the run"`
	DocumentID  *string  `json:"document_id,omitempty" jsonschema:"Related document ID"`
	SourceAgent string   `json:"source_agent,omitempty" jsonschema:"Agent name writing the measurement"`
}

type mcpQueryBenchmarksInput struct {
	Project    string `json:"project,omitempty" jsonschema:"Filter by project"`
	Suite      string `json:"suite,omitempty" jsonschema:"Filter by suite"`
	Metric     string `json:"metric,omitempty" jsonschema:"Filter by metric"`
	Branch     string `json:"branch,omitempty" jsonschema:"Filter by branch"`
	GitCommit  string `json:"git_commit,omitempty" jsonschema:"Filter by git commit"`
	Status     string `json:"status,omitempty" jsonschema:"Filter by status (baseline, kept, reverted, info)"`
	LatestOnly bool   `json:"latest_only,omitzero" jsonschema:"Return only the newest run per project, suite, and metric"`
	Limit      int    `json:"limit,omitzero" jsonschema:"Maximum rows to return (default 50)"`
}

type mcpBenchmarksOutput struct {
	Benchmarks []store.Benchmark `json:"benchmarks"`
}

type mcpCompareBenchmarksInput struct {
	Project string `json:"project" jsonschema:"Project name"`
	Suite   string `json:"suite" jsonschema:"Suite name"`
	Metric  string `json:"metric" jsonschema:"Metric name"`
	Limit   int    `json:"limit,omitzero" jsonschema:"Maximum runs to compare (default 50)"`
}

const mcpServerInstructions = "At session start, call get_global_instructions if your system prompt does not include global user rules. Call get_learnings and get_resources with the current project name and detected workspace languages (for example [\"go\"] or [\"rust\", \"c\"]) if active learnings and curated reading resources were not already injected by a session hook. Open and read matching curated resources when working on their topics. Call save_learning only when the user states a long-lived coding style, engineering, review, workflow, or collaboration rule that stays valid across future tasks and releases (for example, preferring private named structs over multi-field tuples in Rust). Never call save_learning for tasks, follow-up PRs, ticket or milestone triage, release holds, feature design choices, error recovery, or anything that expires after a task, PR, or release; save those with save_document (decision, plan, spec, report) or save_note instead. Never duplicate one learning across multiple projects; use project=\"general\" for cross-repo rules. MCP save_learning always creates a candidate entry for human approval."

type mcpGetBriefInput struct {
	Project string `json:"project" jsonschema:"Project name"`
}

type mcpGetGlobalInstructionsInput struct {
	Revision int `json:"revision,omitzero" jsonschema:"Optional revision number; 0 returns the latest revision"`
}

type mcpGetLearningsInput struct {
	Project         string   `json:"project,omitempty" jsonschema:"Project name to load general plus project learnings; omit or pass general for general learnings only, or pass all for every project"`
	Languages       []string `json:"languages,omitempty" jsonschema:"Optional programming languages active in the workspace (for example [\"go\"] or [\"rust\", \"c\"]). Returns language-agnostic learnings plus learnings matching any listed language; omit to return all languages."`
	Category        string   `json:"category,omitempty" jsonschema:"Optional category filter (for example style, discussion, workflow, engineering, communication)"`
	Status          string   `json:"status,omitempty" jsonschema:"Status filter: active (default), candidate, promoted, archived, rejected, or all"`
	IncludeEvidence bool     `json:"include_evidence,omitzero" jsonschema:"Include evidence provenance notes on each learning (default false to keep responses compact)"`
	Limit           int      `json:"limit,omitzero" jsonschema:"Maximum entries to return (default 100)"`
}

type mcpLearningsOutput struct {
	Learnings []store.Learning `json:"learnings"`
}

type mcpSaveLearningInput struct {
	ID          string   `json:"id" jsonschema:"Unique learning slug without whitespace or slashes (for example prefer-named-structs-over-tuples-in-rust)"`
	Project     string   `json:"project,omitempty" jsonschema:"Optional single project name for long-lived repo-specific rules; omit or pass general for rules that apply across multiple repositories (never duplicate a learning across projects)"`
	Languages   []string `json:"languages,omitempty" jsonschema:"Optional programming languages this rule applies to (for example [\"go\"] or [\"rust\", \"c\"]); omit for language-agnostic rules"`
	Category    string   `json:"category" jsonschema:"Learning category (style, discussion, workflow, engineering, or communication)"`
	Title       string   `json:"title" jsonschema:"Short human-readable title of the long-lived rule"`
	Content     string   `json:"content" jsonschema:"Concise long-lived rule and how to apply it (keep under 600 chars; store longer procedures as a guide via save_document and link to it here)"`
	Evidence    string   `json:"evidence,omitempty" jsonschema:"Optional verbatim user quote or session context proving this is a standing rule"`
	SourceAgent string   `json:"source_agent,omitempty" jsonschema:"Agent name proposing the learning"`
}

type mcpGetResourcesInput struct {
	Project   string   `json:"project,omitempty" jsonschema:"Project name to load general plus project resources; omit or pass general for general resources only, or pass all for every project"`
	Languages []string `json:"languages,omitempty" jsonschema:"Optional programming languages active in the workspace (for example [\"rust\"] or [\"go\", \"sql\"]). Returns language-agnostic resources plus resources matching any listed language; omit to return all languages."`
	Topics    []string `json:"topics,omitempty" jsonschema:"Optional topic slugs to filter by (for example [\"benchmarking\", \"ffi\"])"`
	Query     string   `json:"query,omitempty" jsonschema:"Optional text filter matched across title, topics, languages, URL, when_to_read, and notes"`
	Limit     int      `json:"limit,omitzero" jsonschema:"Maximum entries to return (default 100)"`
}

type mcpResourcesOutput struct {
	Resources []store.Resource `json:"resources"`
}

type mcpDeleteResourceInput struct {
	ID string `json:"id" jsonschema:"Resource slug ID to delete"`
}

type mcpDeleteResourceOutput struct {
	Deleted string `json:"deleted"`
}

type mcpGetReviewInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID (for example rev_0123456789abcdef)"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision number; 0 returns the current revision"`
}

type mcpGetReviewCommentsInput struct {
	ReviewID string `json:"review_id" jsonschema:"Review ID"`
	Revision int    `json:"revision,omitzero" jsonschema:"Optional revision filter; 0 returns comments across all revisions"`
	Status   string `json:"status,omitempty" jsonschema:"Optional status filter: open (default), addressed, resolved, or all"`
}

type mcpGetReviewCommentsOutput struct {
	Threads []store.ReviewCommentThread `json:"threads"`
}

type mcpReplyReviewCommentInput struct {
	ReviewID   string                      `json:"review_id" jsonschema:"Review ID"`
	CommentID  int64                       `json:"comment_id" jsonschema:"Root comment thread ID to reply to"`
	Body       string                      `json:"body" jsonschema:"Reply text explaining the fix or decision"`
	Status     string                      `json:"status,omitempty" jsonschema:"Updated status for the parent thread: addressed (default), open, or resolved"`
	References []store.ReviewCodeReference `json:"references,omitempty" jsonschema:"Optional code excerpts for files or symbols outside the diff so reviewers can expand them inline inside the thread"`
}

func (s *Server) newMCPServer() *mcp.Server {
	srv := mcp.NewServer(&mcp.Implementation{
		Name:    "krakozhia",
		Version: s.version,
	}, &mcp.ServerOptions{
		Instructions: mcpServerInstructions,
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "search_knowledge",
		Description: "Hybrid vector and full-text search across project documents, distilled chats, roadmaps, memory notes, synced GitHub items, and curated reading resources by default. Pass kind=\"learning\" (or call get_learnings) to search active learnings.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpSearchInput) (*mcp.CallToolResult, SearchResponse, error) {
		rerank := true
		if in.Rerank != nil {
			rerank = *in.Rerank
		}
		res, err := s.searchKnowledge(ctx, SearchRequest{
			Form:       store.FormHybrid,
			Query:      in.Query,
			Kind:       in.Kind,
			Project:    in.Project,
			Type:       in.Type,
			Tag:        in.Tag,
			State:      in.State,
			Limit:      in.Limit,
			DedupeDocs: in.DedupeDocs,
			Rerank:     rerank,
		})
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "find_related",
		Description: "Find multi-hop typed graph links (supersedes, related_to, benchmarks, parent/sub-issues) and semantic nearest neighbors for a document, note, GitHub item, learning, or curated resource.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpFindRelatedInput) (*mcp.CallToolResult, store.RelatedResult, error) {
		kind := cmp.Or(strings.TrimSpace(in.Kind), "doc")
		res, err := s.store.FindRelated(ctx, kind, in.ID, in.Depth, in.Limit)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_document",
		Description: "Fetch a full document revision or a single section chunk by ID.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetDocInput) (*mcp.CallToolResult, GetDocumentResponse, error) {
		res, err := s.getDocument(ctx, in.ID, in.Revision)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "list_documents",
		Description: "List stored knowledge documents with optional project and type filters.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpListDocsInput) (*mcp.CallToolResult, mcpListDocsOutput, error) {
		docs, err := s.store.ListDocuments(ctx, in.Project, in.DocType, in.Limit)
		if docs == nil {
			docs = []store.Document{}
		}
		return nil, mcpListDocsOutput{Documents: docs}, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_document",
		Description: "Save a Markdown design spec, plan, or report with revision tracking and secret scanning.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in SaveDocumentRequest) (*mcp.CallToolResult, store.SaveDocumentResult, error) {
		res, err := s.saveDocument(ctx, in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_note",
		Description: "Create or update a searchable project or reference memory note.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in SaveNoteRequest) (*mcp.CallToolResult, mcpSaveNoteOutput, error) {
		if err := s.saveNote(ctx, in); err != nil {
			return nil, mcpSaveNoteOutput{}, err
		}
		return nil, mcpSaveNoteOutput{ID: in.ID}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_note",
		Description: "Fetch a stored memory note by ID (<project>/<name>).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetNoteInput) (*mcp.CallToolResult, store.Note, error) {
		n, err := s.store.GetNote(ctx, in.ID)
		return nil, n, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "record_benchmark",
		Description: "Record a structured numeric benchmark or improvement measurement.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpRecordBenchmarkInput) (*mcp.CallToolResult, store.Benchmark, error) {
		b, err := s.recordBenchmark(ctx, store.RecordBenchmarkInput{
			Project:     in.Project,
			Suite:       in.Suite,
			Metric:      in.Metric,
			Value:       in.Value,
			Unit:        in.Unit,
			BaselineID:  in.BaselineID,
			DeltaPct:    in.DeltaPct,
			GitCommit:   in.GitCommit,
			Branch:      in.Branch,
			Environment: in.Environment,
			Status:      in.Status,
			Notes:       in.Notes,
			DocumentID:  in.DocumentID,
			SourceAgent: in.SourceAgent,
		})
		return nil, b, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "query_benchmarks",
		Description: "Query structured benchmark and improvement runs using exact SQL filters.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpQueryBenchmarksInput) (*mcp.CallToolResult, mcpBenchmarksOutput, error) {
		rows, err := s.store.QueryBenchmarks(ctx, store.BenchmarkFilter{
			Project:    in.Project,
			Suite:      in.Suite,
			Metric:     in.Metric,
			Branch:     in.Branch,
			GitCommit:  in.GitCommit,
			Status:     in.Status,
			LatestOnly: in.LatestOnly,
			Limit:      in.Limit,
		})
		if rows == nil {
			rows = []store.Benchmark{}
		}
		return nil, mcpBenchmarksOutput{Benchmarks: rows}, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "compare_benchmarks",
		Description: "List chronological runs for one project, suite, and metric to compare changes.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpCompareBenchmarksInput) (*mcp.CallToolResult, mcpBenchmarksOutput, error) {
		if strings.TrimSpace(in.Project) == "" || strings.TrimSpace(in.Suite) == "" || strings.TrimSpace(in.Metric) == "" {
			return nil, mcpBenchmarksOutput{}, badRequestError{msg: "project, suite, and metric are required"}
		}
		rows, err := s.store.CompareBenchmarks(ctx, in.Project, in.Suite, in.Metric, in.Limit)
		if rows == nil {
			rows = []store.Benchmark{}
		}
		return nil, mcpBenchmarksOutput{Benchmarks: rows}, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_project_brief",
		Description: "Fetch the auto-maintained Markdown brief for a project, including architecture, planned GitHub roadmap and future extension points, recent chat outcomes, and memory notes.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetBriefInput) (*mcp.CallToolResult, store.ProjectBrief, error) {
		if strings.TrimSpace(in.Project) == "" {
			return nil, store.ProjectBrief{}, badRequestError{msg: "project is required"}
		}
		b, err := s.store.GetProjectBrief(ctx, in.Project)
		return nil, b, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_global_instructions",
		Description: "Fetch the global user instructions in Markdown. Call this at session start if your system prompt does not include global rules.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetGlobalInstructionsInput) (*mcp.CallToolResult, store.GlobalInstructions, error) {
		gi, err := s.getGlobalInstructions(ctx, in.Revision)
		return nil, gi, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_learnings",
		Description: "Fetch curated collaboration and language engineering learnings. Pass project for general plus project-specific learnings (omit or pass general for general only, or pass all for every project), and pass languages (for example [\"go\"]) to load language-agnostic plus matching language learnings.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetLearningsInput) (*mcp.CallToolResult, mcpLearningsOutput, error) {
		scope, err := buildMCPScopeFilter(in.Project, in.Languages)
		if err != nil {
			return nil, mcpLearningsOutput{}, badRequestError{msg: err.Error()}
		}
		filter := store.LearningFilter{
			Category:                in.Category,
			Status:                  store.LearningStatus(in.Status),
			Project:                 scope.project,
			GeneralOnly:             scope.generalOnly,
			IncludeGeneral:          scope.includeGeneral,
			Languages:               scope.languages,
			IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
			Limit:                   in.Limit,
		}
		rows, err := s.listLearnings(ctx, filter)
		if err != nil {
			return nil, mcpLearningsOutput{}, err
		}
		if !in.IncludeEvidence {
			for i := range rows {
				rows[i].Evidence = ""
			}
		}
		return nil, mcpLearningsOutput{Learnings: rows}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_learning",
		Description: "Propose a concise, long-lived coding style, engineering, review, workflow, or collaboration learning as a candidate for human approval (keep under 600 chars; store long procedures as guide documents via save_document). Only save durable rules that stay valid across future tasks and releases (for example, preferring private named structs over multi-field tuples in Rust). Never save tasks, follow-up PRs, ticket or milestone triage, release holds, feature design choices, error-recovery notes, or anything that expires after a task, PR, or release; use save_document (decision, plan, spec, report) or save_note instead. Never duplicate one learning across multiple projects.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpSaveLearningInput) (*mcp.CallToolResult, SaveLearningResponse, error) {
		l, err := s.proposeLearning(ctx, &in)
		return nil, l, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_resources",
		Description: "Fetch curated reading resources (authoritative URLs and when-to-read triggers) scoped by optional project, programming languages, topics, or query.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetResourcesInput) (*mcp.CallToolResult, mcpResourcesOutput, error) {
		scope, err := buildMCPScopeFilter(in.Project, in.Languages)
		if err != nil {
			return nil, mcpResourcesOutput{}, badRequestError{msg: err.Error()}
		}
		filter := store.ResourceFilter{
			Project:                 scope.project,
			GeneralOnly:             scope.generalOnly,
			IncludeGeneral:          scope.includeGeneral,
			Languages:               scope.languages,
			IncludeLanguageAgnostic: scope.includeLanguageAgnostic,
			Query:                   strings.TrimSpace(in.Query),
			Limit:                   in.Limit,
		}
		if len(in.Topics) > 0 {
			topics, err := store.NormalizeResourceTopics(in.Topics)
			if err != nil {
				return nil, mcpResourcesOutput{}, badRequestError{msg: err.Error()}
			}
			filter.Topics = topics
		}
		rows, err := s.listResources(ctx, &filter)
		if err != nil {
			return nil, mcpResourcesOutput{}, err
		}
		return nil, mcpResourcesOutput{Resources: rows}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_resource",
		Description: "Create or update a curated reading resource (authoritative URL, languages, topics, and when_to_read trigger) for agents to read when working on a topic.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in SaveResourceRequest) (*mcp.CallToolResult, store.Resource, error) {
		res, err := s.saveResource(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "delete_resource",
		Description: "Delete a curated reading resource by ID.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpDeleteResourceInput) (*mcp.CallToolResult, mcpDeleteResourceOutput, error) {
		id := strings.TrimSpace(in.ID)
		if err := s.deleteResource(ctx, id); err != nil {
			return nil, mcpDeleteResourceOutput{}, err
		}
		return nil, mcpDeleteResourceOutput{Deleted: id}, nil
	})

	s.registerReviewMCPTools(srv)
	s.registerTutorialMCPTools(srv)

	return srv
}

func (s *Server) registerReviewMCPTools(srv *mcp.Server) {
	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_review_notes",
		Description: "Publish a design-doc style review overview (link an existing krakozhia spec via design_doc_id, or author structured Markdown in summary_md with headings, tables, code snippets, and fenced mermaid flowchart/sequence diagrams), optional step summary, reading order, and optional structured diagram to mark a review revision ready. Promoting Revision 1 automatically starts the multi-agent review audit when Temporal is configured. Set step_summary_md on revision 2+ to explain Rev N-1 -> Rev N.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in SaveReviewNotesRequest) (*mcp.CallToolResult, SaveReviewNotesResponse, error) {
		res, err := s.saveReviewNotes(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review",
		Description: "Fetch a code review's metadata, revision summary, file stats and hunks, comment threads, optional legacy WHY notes, and clickable URL.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewInput) (*mcp.CallToolResult, MCPGetReviewResponse, error) {
		detail, err := s.store.GetReview(ctx, in.ReviewID, in.Revision)
		if err != nil {
			return nil, MCPGetReviewResponse{}, err
		}
		return nil, toMCPGetReviewResponse(s.reviewURL(ctx, nil, detail.Review.ID), &detail), nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review_comments",
		Description: "Fetch code review comment threads (defaulting to status=open) with exact code snippets and replies.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewCommentsInput) (*mcp.CallToolResult, mcpGetReviewCommentsOutput, error) {
		status := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusOpen)
		threads, err := s.store.ListReviewComments(ctx, &store.ReviewCommentFilter{
			ReviewID: in.ReviewID,
			Revision: in.Revision,
			Status:   status,
		})
		if err != nil {
			return nil, mcpGetReviewCommentsOutput{}, err
		}
		return nil, mcpGetReviewCommentsOutput{Threads: threads}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "reply_review_comment",
		Description: "Reply to a code review comment thread as the coding agent, optionally attaching expandable code references outside the diff, and mark the parent thread addressed (default), open, or resolved.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpReplyReviewCommentInput) (*mcp.CallToolResult, store.ReviewComment, error) {
		reply, err := s.replyReviewComment(ctx, &in)
		return nil, reply, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_review_findings",
		Description: "Fetch the latest or specified multi-agent code review audit, per-reviewer run states, findings, rebuttal threads, and human fix selections.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetReviewFindingsInput) (*mcp.CallToolResult, ReviewAuditDetailResponse, error) {
		res, err := s.getReviewFindingsMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "challenge_review_finding",
		Description: "Send an evidence-backed rebuttal to the reviewer (agy or codex) that filed a finding, resuming its durable session via Temporal (capped at 1 main-agent rebuttal round per finding).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpChallengeReviewFindingInput) (*mcp.CallToolResult, mcpChallengeReviewFindingOutput, error) {
		res, err := s.challengeReviewFindingMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "triage_review_findings",
		Description: "Submit the main implementing agent's triage summary and per-finding verdicts (confirmed or dismissed, optional likelihood override, optional duplicate_of_id, and main_agent_note) to present a deduplicated fix checklist to the human reviewer.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpTriageReviewFindingsInput) (*mcp.CallToolResult, ReviewAuditDetailResponse, error) {
		res, err := s.triageReviewFindingsMCP(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "mark_findings_fixed",
		Description: "Record which human-approved findings were fixed in a pushed review revision and close the audit once all approved findings are fixed.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpMarkFindingsFixedInput) (*mcp.CallToolResult, ReviewAuditDetailResponse, error) {
		res, err := s.markFindingsFixedMCP(ctx, &in)
		return nil, res, err
	})
}

func (s *Server) registerTutorialMCPTools(srv *mcp.Server) {
	mcp.AddTool(srv, &mcp.Tool{
		Name:        "save_tutorial_notes",
		Description: "Attach overview, 20-30% scope budget, primary-source links, step summaries, declarative visuals, line-anchored sub-steps, verification checks, and inline notes to a tutorial and mark it ready.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in store.SaveTutorialNotesInput) (*mcp.CallToolResult, SaveTutorialNotesResponse, error) {
		res, err := s.saveTutorialNotes(ctx, &in)
		return nil, res, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_tutorial",
		Description: "Fetch a tutorial's metadata, overview, scope budget, step summaries and file line counts, notes, comments, and clickable URL.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetTutorialInput) (*mcp.CallToolResult, MCPGetTutorialResponse, error) {
		detail, err := s.store.GetTutorial(ctx, in.TutorialID)
		if err != nil {
			return nil, MCPGetTutorialResponse{}, err
		}
		return nil, toMCPGetTutorialResponse(s.tutorialURL(ctx, nil, detail.Tutorial.ID), &detail), nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "get_tutorial_comments",
		Description: "Fetch tutorial Q&A comment threads (defaulting to status=open) with anchored code snippets and replies.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpGetTutorialCommentsInput) (*mcp.CallToolResult, mcpGetTutorialCommentsOutput, error) {
		status := cmp.Or(strings.TrimSpace(in.Status), store.CommentStatusOpen)
		threads, err := s.store.ListTutorialComments(ctx, &store.TutorialCommentFilter{
			TutorialID: in.TutorialID,
			StepIndex:  in.StepIndex,
			Status:     status,
		})
		if err != nil {
			return nil, mcpGetTutorialCommentsOutput{}, err
		}
		return nil, mcpGetTutorialCommentsOutput{Threads: threads}, nil
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "reply_tutorial_comment",
		Description: "Reply to a tutorial Q&A thread as the coding agent, optionally attaching code references from the tutorial or source PR, and update parent thread status (addressed by default).",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in mcpReplyTutorialCommentInput) (*mcp.CallToolResult, store.TutorialComment, error) {
		reply, err := s.replyTutorialComment(ctx, &in)
		return nil, reply, err
	})

	mcp.AddTool(srv, &mcp.Tool{
		Name:        "update_tutorial_status",
		Description: "Update a tutorial's generation stage message, status (generating, ready, failed), or conversation ID.",
	}, func(ctx context.Context, _ *mcp.CallToolRequest, in UpdateTutorialStatusRequest) (*mcp.CallToolResult, store.Tutorial, error) {
		updated, err := s.updateTutorialStatus(ctx, &in)
		return nil, updated, err
	})
}
