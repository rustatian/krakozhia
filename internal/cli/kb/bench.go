package kb

import (
	"context"
	"errors"
	"fmt"
	"io"
	"strconv"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/rustatian/krakozhia/internal/cli/clibase"
	"github.com/rustatian/krakozhia/internal/store"
)

// NewBenchCmd builds the "bench" CLI command group.
func NewBenchCmd(env *clibase.Env) *cobra.Command {
	cmd := &cobra.Command{
		Use:     "bench",
		GroupID: clibase.GroupWriting,
		Short:   "Record, query, and compare structured benchmark metrics",
		Long:    "Store, filter, and compare numeric benchmark results linked to git commits, branches, environments, and supporting report documents.",
		Example: `  krakozhia bench record --project rapira --suite lexer --metric throughput --value 420.5 --unit MB/s --status kept --doc rapira/lexer-bench
  krakozhia bench query --project rapira --latest
  krakozhia bench compare --project rapira --suite lexer --metric throughput`,
		RunE: clibase.RunCommandGroup,
	}
	cmd.AddCommand(
		newBenchRecordCmd(env),
		newBenchQueryCmd(env),
		newBenchCompareCmd(env),
	)
	return cmd
}

func newBenchRecordCmd(env *clibase.Env) *cobra.Command {
	var (
		project  string
		suite    string
		metric   string
		value    float64
		unit     string
		baseline int64
		delta    string
		commit   string
		branch   string
		envName  string
		status   string
		notes    string
		docID    string
		agent    string
	)
	cmd := &cobra.Command{
		Use:   "record",
		Short: "Record one numeric benchmark measurement",
		Long: `Record a structured benchmark measurement on the server.
Required flags: --project, --suite, --metric, and --unit (--value defaults to 0).
Pass --doc to link the measurement to a report document stored via "krakozhia save".`,
		Example: `  krakozhia bench record --project krakozhia --suite eval --metric recall@3 --value 0.92 --unit ratio --status baseline --commit abc1234 --branch main
  krakozhia bench record --project rapira --suite parse --metric p95 --value 12.4 --unit ms --baseline 7 --delta -8.2 --status kept --doc rapira/parse-opt`,
		Args: clibase.NoArgsUsage,
		RunE: func(c *cobra.Command, _ []string) error {
			if project == "" || suite == "" || metric == "" || unit == "" {
				return errors.New("usage: krakozhia bench record --project P --suite S --metric M --value V --unit U [options]")
			}
			var deltaPtr *float64
			if delta != "" {
				d, err := strconv.ParseFloat(strings.TrimSpace(delta), 64)
				if err != nil {
					return fmt.Errorf("invalid --delta %q: %w", delta, err)
				}
				deltaPtr = new(d)
			}
			client, cfg, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			sourceAgent := agent
			if !c.Flags().Changed("agent") {
				sourceAgent = cfg.SourceAgent
			}
			in := store.RecordBenchmarkInput{
				Project:     project,
				Suite:       suite,
				Metric:      metric,
				Value:       value,
				Unit:        unit,
				DeltaPct:    deltaPtr,
				GitCommit:   commit,
				Branch:      branch,
				Environment: envName,
				Status:      status,
				Notes:       notes,
				SourceAgent: sourceAgent,
			}
			if baseline > 0 {
				in.BaselineID = new(baseline)
			}
			if docID != "" {
				in.DocumentID = new(docID)
			}
			b, err := client.RecordBenchmark(context.Background(), in)
			if err != nil {
				return err
			}
			deltaStr := "-"
			if b.DeltaPct != nil {
				deltaStr = fmt.Sprintf("%+.2f%%", *b.DeltaPct)
			}
			_, err = fmt.Fprintf(env.Stdout, "id=%d project=%s suite=%s metric=%s value=%g %s delta=%s status=%s\n",
				b.ID, b.Project, b.Suite, b.Metric, b.Value, b.Unit, deltaStr, b.Status)
			return err
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Required project slug")
	cmd.Flags().StringVar(&suite, "suite", "", "Required benchmark suite name")
	cmd.Flags().StringVar(&metric, "metric", "", "Required metric name")
	cmd.Flags().Float64Var(&value, "value", 0, "Measured numeric metric value")
	cmd.Flags().StringVar(&unit, "unit", "", "Required metric unit (for example ms, ns/op, MB/s, ratio)")
	cmd.Flags().Int64Var(&baseline, "baseline", 0, "Optional baseline benchmark ID for server-computed delta")
	cmd.Flags().StringVar(&delta, "delta", "", "Optional numeric percent delta override (for example -8.2 or 12.5)")
	cmd.Flags().StringVar(&commit, "commit", "", "Git commit SHA")
	cmd.Flags().StringVar(&branch, "branch", "", "Git branch name")
	cmd.Flags().StringVar(&envName, "env", "", "Hardware or runtime environment label")
	cmd.Flags().StringVar(&status, "status", "info", "Outcome status: baseline, kept, reverted, or info")
	cmd.Flags().StringVar(&notes, "notes", "", "Short run context or command notes")
	cmd.Flags().StringVar(&docID, "doc", "", "Related krakozhia document ID (<project>/<name>)")
	cmd.Flags().StringVar(&agent, "agent", "", "Source agent name (defaults to source_agent in config)")
	return cmd
}

func newBenchQueryCmd(env *clibase.Env) *cobra.Command {
	var (
		project string
		suite   string
		metric  string
		branch  string
		commit  string
		status  string
		latest  bool
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "query",
		Short:   "Query recorded benchmarks with optional filters",
		Long:    "Filter recorded benchmark runs by project, suite, metric, branch, commit, or status. Pass --latest to show only the latest run per project/suite/metric.",
		Example: "  krakozhia bench query --project rapira --suite lexer --latest -k 25",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			rows, err := client.QueryBenchmarks(context.Background(), store.BenchmarkFilter{
				Project:    project,
				Suite:      suite,
				Metric:     metric,
				Branch:     branch,
				GitCommit:  commit,
				Status:     status,
				LatestOnly: latest,
				Limit:      limit,
			})
			if err != nil {
				return err
			}
			return printBenchRows(env.Stdout, rows)
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Filter by project slug")
	cmd.Flags().StringVar(&suite, "suite", "", "Filter by suite name")
	cmd.Flags().StringVar(&metric, "metric", "", "Filter by metric name")
	cmd.Flags().StringVar(&branch, "branch", "", "Filter by git branch")
	cmd.Flags().StringVar(&commit, "commit", "", "Filter by git commit SHA")
	cmd.Flags().StringVar(&status, "status", "", "Filter by status: baseline, kept, reverted, or info")
	cmd.Flags().BoolVar(&latest, "latest", false, "Return only the latest run per project, suite, and metric")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of rows to return")
	return cmd
}

func newBenchCompareCmd(env *clibase.Env) *cobra.Command {
	var (
		project string
		suite   string
		metric  string
		limit   int
	)
	cmd := &cobra.Command{
		Use:     "compare",
		Short:   "Compare recorded runs over time for one project, suite, and metric",
		Long:    "Show the historical series of benchmark runs for a specific --project, --suite, and --metric combination.",
		Example: "  krakozhia bench compare --project rapira --suite lexer --metric throughput -k 20",
		Args:    clibase.NoArgsUsage,
		RunE: func(_ *cobra.Command, _ []string) error {
			if project == "" || suite == "" || metric == "" {
				return errors.New("usage: krakozhia bench compare --project P --suite S --metric M [-k N]")
			}
			client, _, err := env.LoadClient()
			if err != nil {
				return err
			}
			defer func() { _ = client.Close() }()
			rows, err := client.CompareBenchmarks(context.Background(), project, suite, metric, limit)
			if err != nil {
				return err
			}
			return printBenchRows(env.Stdout, rows)
		},
	}
	cmd.Flags().StringVar(&project, "project", "", "Required project slug")
	cmd.Flags().StringVar(&suite, "suite", "", "Required suite name")
	cmd.Flags().StringVar(&metric, "metric", "", "Required metric name")
	cmd.Flags().IntVarP(&limit, "limit", "k", 50, "Maximum number of rows to return")
	return cmd
}

func printBenchRows(stdout io.Writer, rows []store.Benchmark) error {
	for i := range rows {
		b := &rows[i]
		deltaStr := "-"
		if b.DeltaPct != nil {
			deltaStr = fmt.Sprintf("%+.2f%%", *b.DeltaPct)
		}
		if _, err := fmt.Fprintf(stdout, "#%d\t%s\t%s\t%s\t%g %s\t%s\t%s\t%s\t%s\n",
			b.ID, b.Project, b.Suite, b.Metric, b.Value, b.Unit, deltaStr, b.Status,
			b.RecordedAt.UTC().Format(time.DateOnly), b.Notes); err != nil {
			return err
		}
	}
	return nil
}
