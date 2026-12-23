package store_test

import (
	"slices"
	"testing"

	"github.com/rustatian/krakozhia/internal/store"
)

func TestInferReviewLanguage(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name string
		path string
		want string
	}{
		{name: "backslash_dockerfile", path: `dir\Dockerfile`, want: "docker"},
		{name: "backslash_dockerfile_suffix", path: `dir\Dockerfile.worker`, want: "docker"},
		{name: "cpp_hh", path: "include/foo.hh", want: "cpp"},
		{name: "cpp_hxx", path: "include/foo.hxx", want: "cpp"},
		{name: "terraform_tf", path: "infra/main.tf", want: "terraform"},
		{name: "terraform_hcl", path: "infra/env.hcl", want: "terraform"},
		{name: "ruby_rb", path: "lib/app.rb", want: "ruby"},
		{name: "kotlin_kt", path: "src/Main.kt", want: "kotlin"},
		{name: "csharp_cs", path: "src/Program.cs", want: "csharp"},
		{name: "markdown_mdx", path: "docs/intro.mdx", want: "markdown"},
		{name: "protobuf_proto", path: "proto/api.proto", want: "protobuf"},
		{name: "dotfile_gitignore", path: ".gitignore", want: ""},
		{name: "lockfile_cargo", path: "Cargo.lock", want: ""},
		{name: "lockfile_go_sum", path: "go.sum", want: ""},
		{name: "unknown_extension", path: "notes.unknown", want: ""},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.InferReviewLanguage(tc.path); got != tc.want {
				t.Fatalf("InferReviewLanguage(%q) = %q, want %q", tc.path, got, tc.want)
			}
		})
	}
}

func TestCollectReviewLanguages(t *testing.T) {
	t.Parallel()

	cases := []struct {
		name  string
		files []store.ReviewFile
		metas []store.ReviewFileMeta
		want  []string
	}{
		{
			name: "skips_context_omitted_lockfiles_dotfiles_unknown",
			files: []store.ReviewFile{
				{Path: "context.rs", ChangeType: store.FileChangeContext, Language: "rust"},
				{Path: "big.py", ChangeType: store.FileChangeModified, OmittedReason: "too_large", Language: "python"},
				{Path: "Cargo.lock", ChangeType: store.FileChangeModified},
				{Path: "go.sum", ChangeType: store.FileChangeModified},
				{Path: "package-lock.json", ChangeType: store.FileChangeModified},
				{Path: "pnpm-lock.yaml", ChangeType: store.FileChangeModified},
				{Path: "Package.resolved", ChangeType: store.FileChangeModified},
				{Path: ".gitignore", ChangeType: store.FileChangeModified},
				{Path: "notes.unknown", ChangeType: store.FileChangeModified},
				{Path: "cmd/main.go", ChangeType: store.FileChangeAdded, Language: " golang "},
				{Path: "proto/api.proto", ChangeType: store.FileChangeAdded},
			},
			metas: []store.ReviewFileMeta{
				{Path: "context.rs", ChangeType: store.FileChangeContext, Language: "rust"},
				{Path: "big.py", ChangeType: store.FileChangeModified, OmittedReason: "too_large", Language: "python"},
				{Path: "Cargo.lock", ChangeType: store.FileChangeModified},
				{Path: "go.sum", ChangeType: store.FileChangeModified},
				{Path: "package-lock.json", ChangeType: store.FileChangeModified},
				{Path: "pnpm-lock.yaml", ChangeType: store.FileChangeModified},
				{Path: "Package.resolved", ChangeType: store.FileChangeModified},
				{Path: ".gitignore", ChangeType: store.FileChangeModified},
				{Path: "notes.unknown", ChangeType: store.FileChangeModified},
				{Path: "cmd/main.go", ChangeType: store.FileChangeAdded, Language: " golang "},
				{Path: "proto/api.proto", ChangeType: store.FileChangeAdded},
			},
			want: []string{"go", "protobuf"},
		},
		{
			name: "backslash_lockfile_skipped",
			files: []store.ReviewFile{
				{Path: `sub\Cargo.lock`, ChangeType: store.FileChangeModified, Language: "toml"},
				{Path: `dir\Dockerfile.dev`, ChangeType: store.FileChangeAdded},
			},
			metas: []store.ReviewFileMeta{
				{Path: `sub\Cargo.lock`, ChangeType: store.FileChangeModified, Language: "toml"},
				{Path: `dir\Dockerfile.dev`, ChangeType: store.FileChangeAdded},
			},
			want: []string{"docker"},
		},
	}

	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			t.Parallel()
			if got := store.CollectReviewLanguages(tc.files); !slices.Equal(got, tc.want) {
				t.Fatalf("CollectReviewLanguages() = %v, want %v", got, tc.want)
			}
			if got := store.CollectReviewFileMetaLanguages(tc.metas); !slices.Equal(got, tc.want) {
				t.Fatalf("CollectReviewFileMetaLanguages() = %v, want %v", got, tc.want)
			}
		})
	}
}
