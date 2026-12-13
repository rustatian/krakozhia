package chunk_test

import (
	"slices"
	"strings"
	"testing"

	"github.com/rustatian/krakozhia/internal/chunk"
)

func TestTitle(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		md   string
		want string
	}{
		{
			name: "first level one heading",
			md:   "intro\n# Central Knowledge Base\n## Summary\n",
			want: "Central Knowledge Base",
		},
		{
			name: "no level one heading",
			md:   "## Summary\n\nBody text.\n",
			want: "",
		},
		{
			name: "ignore hash inside fenced code block",
			md:   "```sh\n# shell comment\n```\n# Real Title\n",
			want: "Real Title",
		},
		{
			name: "four backtick fence ignores nested triple backtick closing",
			md:   "````markdown\n```sh\n# inner comment\n```\n# Still Inside Outer Fence\n````\n# Outer Real Title\n",
			want: "Outer Real Title",
		},
		{
			name: "inline triple backticks do not open code fence",
			md:   "```inline```\n# Heading After Inline\n",
			want: "Heading After Inline",
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := chunk.Title(tc.md); got != tc.want {
				t.Fatalf("Title() = %q, want %q", got, tc.want)
			}
		})
	}
}

func TestSplit(t *testing.T) {
	t.Parallel()

	p1 := strings.Repeat("alpha ", 220) + "tailone"   // 1327 runes
	p2 := strings.Repeat("beta ", 220) + "tailtwo"    // 1107 runes
	wordPara := strings.Repeat("token ", 420) + "end" // 2523 runes
	unbroken := strings.Repeat("c", 2300)

	cases := []struct {
		name          string
		md            string
		fallbackTitle string
		want          []chunk.Section
	}{
		{
			name:          "nested h1 to h4 headings drop empty parent and reset deeper levels",
			md:            "# Design\n\n## Architecture\n### Storage\n#### Indexes\nPostgres holds chunks.\n\n### Search\nHybrid RRF.\n",
			fallbackTitle: "design",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Design > Architecture > Storage > Indexes", Content: "Postgres holds chunks."},
				{Index: 1, HeadingPath: "Design > Architecture > Search", Content: "Hybrid RRF."},
			},
		},
		{
			name:          "fenced code hash ignored as heading",
			md:            "# Guide\n\n```bash\n# not a heading\necho ok\n```\n",
			fallbackTitle: "guide",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Guide", Content: "```bash\n# not a heading\necho ok\n```"},
			},
		},
		{
			name:          "four backtick fence keeps inner triple backticks and headings inside section",
			md:            "# Guide\n\n````markdown\n```sh\n# comment\n```\n## Not A Section\n````\n",
			fallbackTitle: "guide",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Guide", Content: "````markdown\n```sh\n# comment\n```\n## Not A Section\n````"},
			},
		},
		{
			name:          "document without h1 uses fallback title",
			md:            "Plain intro paragraph.\n\n## Details\nBody here.\n",
			fallbackTitle: "notes",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "notes", Content: "Plain intro paragraph."},
				{Index: 1, HeadingPath: "notes > Details", Content: "Body here."},
			},
		},
		{
			name:          "section above 2000 runes splits on paragraph boundary with overlap",
			md:            "# Bench\n\n## Run\n" + p1 + "\n\n" + p2 + "\n",
			fallbackTitle: "bench",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Bench > Run", Content: p1},
				{Index: 1, HeadingPath: "Bench > Run", Content: strings.Repeat("alpha ", 32) + "tailone\n\n" + p2},
			},
		},
		{
			name:          "oversized paragraph with spaces splits on word boundary with overlap",
			md:            "# Words\n" + wordPara + "\n",
			fallbackTitle: "words",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Words", Content: strings.TrimSpace(strings.Repeat("token ", 333))},
				{Index: 1, HeadingPath: "Words", Content: strings.Repeat("token ", 120) + "end"},
			},
		},
		{
			name:          "single unbroken paragraph splits at 2000 runes with 200-rune overlap",
			md:            "# Big\n" + unbroken + "\n",
			fallbackTitle: "big",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Big", Content: strings.Repeat("c", 2000)},
				{Index: 1, HeadingPath: "Big", Content: strings.Repeat("c", 500)},
			},
		},
		{
			name:          "fenced code block with blank lines stays intact across section split",
			md:            "# Code\n\n" + p1 + "\n\n```go\n" + strings.Repeat("func one() {}\n", 30) + "\n" + strings.Repeat("func two() {}\n", 30) + "```\n",
			fallbackTitle: "code",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "Code", Content: p1},
				{Index: 1, HeadingPath: "Code", Content: strings.Repeat("alpha ", 32) + "tailone\n\n```go\n" + strings.Repeat("func one() {}\n", 30) + "\n" + strings.Repeat("func two() {}\n", 30) + "```"},
			},
		},
		{
			name:          "prose following fenced code block does not inherit half-fence overlap",
			md:            "# CodeFirst\n\n```go\n" + strings.Repeat("var x = 1\n", 120) + "```\n\n" + p2 + "\n",
			fallbackTitle: "codefirst",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "CodeFirst", Content: "```go\n" + strings.Repeat("var x = 1\n", 120) + "```"},
				{Index: 1, HeadingPath: "CodeFirst", Content: p2},
			},
		},
		{
			name:          "short prose after fenced code block does not overlap past closing fence",
			md:            "# CodeCaption\n\n```go\n" + strings.Repeat("var x = 1\n", 120) + "```\n\nShort caption after code.\n\n" + p2 + "\n",
			fallbackTitle: "codecaption",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "CodeCaption", Content: "```go\n" + strings.Repeat("var x = 1\n", 120) + "```\n\nShort caption after code."},
				{Index: 1, HeadingPath: "CodeCaption", Content: "Short caption after code.\n\n" + p2},
			},
		},
		{
			name:          "oversized fenced code block splits on line boundaries with balanced fences",
			md:            "# HugeCode\n\n```go\n" + strings.Repeat("fmt.Println(\"line\")\n", 110) + "```\n",
			fallbackTitle: "hugecode",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "HugeCode", Content: "```go\n" + strings.Repeat("fmt.Println(\"line\")\n", 99) + "```"},
				{Index: 1, HeadingPath: "HugeCode", Content: "```go\n" + strings.Repeat("fmt.Println(\"line\")\n", 11) + "```"},
			},
		},
		{
			name:          "tilde fenced block with blank lines stays intact",
			md:            "# SQL\n\n" + p1 + "\n\n~~~sql\n" + strings.Repeat("SELECT 1;\n", 40) + "\n" + strings.Repeat("SELECT 2;\n", 40) + "~~~\n",
			fallbackTitle: "sql",
			want: []chunk.Section{
				{Index: 0, HeadingPath: "SQL", Content: p1},
				{Index: 1, HeadingPath: "SQL", Content: strings.Repeat("alpha ", 32) + "tailone\n\n~~~sql\n" + strings.Repeat("SELECT 1;\n", 40) + "\n" + strings.Repeat("SELECT 2;\n", 40) + "~~~"},
			},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			got := chunk.Split(tc.md, tc.fallbackTitle)
			if !slices.Equal(got, tc.want) {
				t.Fatalf("Split() = %#v, want %#v", got, tc.want)
			}
		})
	}
}
