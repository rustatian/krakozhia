package hooks

import (
	"bufio"
	"cmp"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"math"
	"os"
	"slices"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/api"
	"github.com/rustatian/krakozhia/internal/apiclient"
	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

type evalPrompt struct {
	Prompt        string   `json:"prompt"`
	Project       string   `json:"project"`
	FilterProject string   `json:"filter_project,omitempty"`
	Kind          string   `json:"kind,omitempty"`
	Relevant      []string `json:"relevant"`
}

type evalSummary struct {
	Form            string
	RecallAtK       float64
	MRR             float64
	NDCGAtK         float64
	FalseInjections int
	NegativeCount   int
	FalseInjectRate float64
	DegradedCount   int
	TotalPrompts    int
	P50Ms           float64
	P95Ms           float64
	PosDistP50      string
	PosDistP90      string
	NegDistMin      string
	PosTextP50      string
	NegTextMax      string
	PosRerankP50    string
	NegRerankMax    string
}

type evalOptions struct {
	kind      string
	maxDist   float64
	minText   float64
	minRerank float64
	k         int
}

// NewEvalCmd builds the "eval" CLI command.
func NewEvalCmd(env *clibase.Env) *cobra.Command {
	var (
		rerank    bool
		kind      string
		maxDist   float64
		minText   float64
		minRerank float64
		limit     int
	)
	cmd := &cobra.Command{
		Use:     "eval <testset.jsonl>",
		GroupID: clibase.GroupOps,
		Short:   "Evaluate search and recall gating against a JSONL testset",
		Long: `Run text, vector, hybrid, and optional hybrid+rerank queries against the server for every prompt in <testset.jsonl>.
Reports recall@K, MRR, NDCG@K, false-injection rate, degraded fallback counts, latency percentiles, and score distributions.
When threshold or limit flags are omitted, values from client config (max_distance, min_text_score, min_rerank_score, max_pointers) are used.`,
		Example: `  krakozhia eval eval/testset.jsonl
  krakozhia eval --rerank --kind "" -k 5 --max-distance 0.40 eval/testset.jsonl`,
		Args: clibase.ExactArgsUsage(1),
		RunE: func(c *cobra.Command, args []string) error {
			client, cfg, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			opts := evalOptions{
				kind:      kind,
				maxDist:   maxDist,
				minText:   minText,
				minRerank: minRerank,
				k:         limit,
			}
			if !c.Flags().Changed("max-distance") {
				opts.maxDist = cfg.MaxDistance
			}
			if !c.Flags().Changed("min-text-score") {
				opts.minText = cfg.MinTextScore
			}
			if !c.Flags().Changed("min-rerank-score") {
				opts.minRerank = cfg.MinRerankScore
			}
			if !c.Flags().Changed("limit") {
				opts.k = cfg.MaxPointers
			}
			if opts.k <= 0 {
				return fmt.Errorf("invalid -k %d: must be positive", opts.k)
			}
			if math.IsNaN(opts.maxDist) || math.IsInf(opts.maxDist, 0) || math.IsNaN(opts.minText) || math.IsInf(opts.minText, 0) || math.IsNaN(opts.minRerank) || math.IsInf(opts.minRerank, 0) {
				return errors.New("invalid gate threshold: flags must be finite numbers")
			}

			prompts, err := loadTestset(args[0])
			if err != nil {
				return err
			}
			forms := []string{store.FormText, store.FormVector, store.FormHybrid}
			if rerank {
				forms = append(forms, "hybrid+rerank")
			}

			if _, err := fmt.Fprintf(env.Stdout, "Evaluating %d prompts (k=%d max_distance=%.3f min_text_score=%.3f min_rerank_score=%.3f kind=%q)\n",
				len(prompts), opts.k, opts.maxDist, opts.minText, opts.minRerank, opts.kind); err != nil {
				return err
			}
			if _, err := fmt.Fprintf(env.Stdout, "%-14s  recall@%-2d  mrr    ndcg@%-2d  false_inj        degraded  p50_ms  p95_ms  pos_d50  pos_d90  neg_dmin  pos_t50  neg_tmax  pos_r50  neg_rmax\n",
				"form", opts.k, opts.k); err != nil {
				return err
			}

			for _, form := range forms {
				s, err := evalForm(context.Background(), client, prompts, form, opts)
				if err != nil {
					return err
				}
				falsePct := fmt.Sprintf("(%.1f%%)", s.FalseInjectRate*100.0)
				if _, err := fmt.Fprintf(env.Stdout, "%-14s  %8.3f  %.3f  %6.3f  %2d/%-2d %-8s  %2d/%-5d  %6.1f  %6.1f  %7s  %7s  %8s  %7s  %8s  %7s  %8s\n",
					s.Form, s.RecallAtK, s.MRR, s.NDCGAtK, s.FalseInjections, s.NegativeCount, falsePct,
					s.DegradedCount, s.TotalPrompts,
					s.P50Ms, s.P95Ms, s.PosDistP50, s.PosDistP90, s.NegDistMin, s.PosTextP50, s.NegTextMax, s.PosRerankP50, s.NegRerankMax); err != nil {
					return err
				}
			}
			return nil
		},
	}
	cmd.Flags().BoolVar(&rerank, "rerank", false, "Also evaluate hybrid+rerank form")
	cmd.Flags().StringVar(&kind, "kind", "note", "Kind filter: note, doc, github, learning, resource, or empty string for all")
	cmd.Flags().Float64Var(&maxDist, "max-distance", clibase.DefaultMaxDistance, "Recall gate vector distance limit (defaults to config max_distance)")
	cmd.Flags().Float64Var(&minText, "min-text-score", clibase.DefaultMinTextScore, "Recall gate full-text score floor (defaults to config min_text_score)")
	cmd.Flags().Float64Var(&minRerank, "min-rerank-score", clibase.DefaultMinRerankScore, "Recall gate cross-encoder logit floor (defaults to config min_rerank_score)")
	cmd.Flags().IntVarP(&limit, "limit", "k", clibase.DefaultMaxPointers, "Top-k cutoff for recall@k, ndcg@k, and gating (defaults to config max_pointers)")
	return cmd
}

func loadTestset(path string) ([]evalPrompt, error) {
	f, err := os.Open(path)
	if err != nil {
		return nil, err
	}
	defer func() { _ = f.Close() }()

	var prompts []evalPrompt
	sc := bufio.NewScanner(f)
	sc.Buffer(make([]byte, 0, 64*1024), 4*1024*1024)
	for sc.Scan() {
		line := strings.TrimSpace(sc.Text())
		if line == "" {
			continue
		}
		var p evalPrompt
		if err := json.Unmarshal([]byte(line), &p); err != nil {
			return nil, fmt.Errorf("parse testset: %w", err)
		}
		prompts = append(prompts, p)
	}
	if err := sc.Err(); err != nil {
		return nil, err
	}
	if len(prompts) == 0 {
		return nil, fmt.Errorf("testset %s is empty", path)
	}
	return prompts, nil
}

func evalForm(ctx context.Context, client *apiclient.Client, prompts []evalPrompt, form string, opts evalOptions) (evalSummary, error) {
	apiForm := form
	useRerank := false
	if form == "hybrid+rerank" {
		apiForm = store.FormHybrid
		useRerank = true
	}

	var (
		latencies  []float64
		posDists   []float64
		negDists   []float64
		posTexts   []float64
		negTexts   []float64
		posReranks []float64
		negReranks []float64
		sumRecall  float64
		sumMRR     float64
		sumNDCG    float64
		posCount   int
		negCount   int
		falseInj   int
		degraded   int
	)

	reqLimit := max(recallCandidateLim, opts.k)
	for _, p := range prompts {
		reqCtx, cancel := context.WithTimeout(ctx, 15*time.Second)
		start := time.Now()
		resp, err := client.Search(reqCtx, api.SearchRequest{
			Form:               apiForm,
			Query:              clibase.TruncateRunes(strings.TrimSpace(p.Prompt), clibase.MaxQueryRunes),
			Kind:               cmp.Or(strings.TrimSpace(p.Kind), opts.kind),
			Project:            strings.TrimSpace(p.FilterProject),
			ExcludeNoteProject: p.Project,
			Limit:              reqLimit,
			DedupeDocs:         true,
			Rerank:             useRerank,
		})
		elapsed := float64(time.Since(start).Microseconds()) / 1000.0
		cancel()
		if err != nil {
			return evalSummary{}, fmt.Errorf("%s search: %w", form, err)
		}
		if resp.Degraded {
			degraded++
			continue
		}
		latencies = append(latencies, elapsed)

		var gated []store.SearchHit
		for i := range resp.Hits {
			h := &resp.Hits[i]
			if clibase.RecallGate(h, opts.maxDist, opts.minText, opts.minRerank) {
				gated = append(gated, *h)
			}
			if len(gated) >= opts.k {
				break
			}
		}

		if len(p.Relevant) == 0 {
			negCount++
			if len(gated) > 0 {
				falseInj++
			}
			if len(resp.Hits) > 0 {
				if resp.Hits[0].Distance != nil {
					negDists = append(negDists, *resp.Hits[0].Distance)
				}
				if resp.Hits[0].TextScore != nil {
					negTexts = append(negTexts, *resp.Hits[0].TextScore)
				}
				if resp.Hits[0].RerankScore != nil {
					negReranks = append(negReranks, *resp.Hits[0].RerankScore)
				}
			}
			continue
		}

		posCount++
		relSet := make(map[string]bool, len(p.Relevant))
		for _, id := range p.Relevant {
			relSet[id] = true
		}
		matched := map[string]bool{}
		firstRank := 0
		for i := range gated {
			if id, ok := matchRelevant(&gated[i], relSet); ok {
				matched[id] = true
				if firstRank == 0 {
					firstRank = i + 1
				}
			}
		}
		sumRecall += float64(len(matched)) / float64(len(relSet))
		if firstRank > 0 {
			sumMRR += 1.0 / float64(firstRank)
		}
		sumNDCG += computeNDCG(gated, relSet, opts.k)

		for i := range resp.Hits {
			h := &resp.Hits[i]
			if _, ok := matchRelevant(h, relSet); ok {
				if h.Distance != nil {
					posDists = append(posDists, *h.Distance)
				}
				if h.TextScore != nil {
					posTexts = append(posTexts, *h.TextScore)
				}
				if h.RerankScore != nil {
					posReranks = append(posReranks, *h.RerankScore)
				}
				break
			}
		}
	}

	s := evalSummary{
		Form:            form,
		FalseInjections: falseInj,
		NegativeCount:   negCount,
		DegradedCount:   degraded,
		TotalPrompts:    len(prompts),
		P50Ms:           percentile(latencies, 0.50),
		P95Ms:           percentile(latencies, 0.95),
		PosDistP50:      fmtOptPct(posDists, 0.50),
		PosDistP90:      fmtOptPct(posDists, 0.90),
		NegDistMin:      fmtOptPct(negDists, 0.00),
		PosTextP50:      fmtOptPct(posTexts, 0.50),
		NegTextMax:      fmtOptPct(negTexts, 1.00),
		PosRerankP50:    fmtOptPct(posReranks, 0.50),
		NegRerankMax:    fmtOptPct(negReranks, 1.00),
	}
	if posCount > 0 {
		s.RecallAtK = sumRecall / float64(posCount)
		s.MRR = sumMRR / float64(posCount)
		s.NDCGAtK = sumNDCG / float64(posCount)
	}
	if negCount > 0 {
		s.FalseInjectRate = float64(falseInj) / float64(negCount)
	}
	return s, nil
}

func computeNDCG(gated []store.SearchHit, relSet map[string]bool, k int) float64 {
	if len(relSet) == 0 || k <= 0 {
		return 0
	}
	idealCount := min(len(relSet), k)
	var idcg float64
	for i := range idealCount {
		idcg += 1.0 / math.Log2(float64(i+2))
	}
	seen := make(map[string]bool, len(relSet))
	var dcg float64
	for i := range gated {
		if i >= k {
			break
		}
		if id, ok := matchRelevant(&gated[i], relSet); ok && !seen[id] {
			seen[id] = true
			dcg += 1.0 / math.Log2(float64(i+2))
		}
	}
	return dcg / idcg
}

func matchRelevant(h *store.SearchHit, rel map[string]bool) (string, bool) {
	if rel[h.ID] {
		return h.ID, true
	}
	if h.Kind == "doc" && h.DocumentID != "" && rel[h.DocumentID] {
		return h.DocumentID, true
	}
	return "", false
}

func percentile(vals []float64, q float64) float64 {
	if len(vals) == 0 {
		return 0
	}
	cp := slices.Clone(vals)
	slices.Sort(cp)
	if q <= 0 {
		return cp[0]
	}
	if q >= 1 {
		return cp[len(cp)-1]
	}
	idx := int(q*float64(len(cp)-1) + 0.5)
	return cp[idx]
}

func fmtOptPct(vals []float64, q float64) string {
	if len(vals) == 0 {
		return "-"
	}
	return fmt.Sprintf("%.3f", percentile(vals, q))
}
