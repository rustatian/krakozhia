package githubsync

import (
	"slices"
	"testing"
)

func TestParseAllowlistFailClosedAndMatching(t *testing.T) {
	t.Run("parse validation", func(t *testing.T) {
		tests := []struct {
			name          string
			ownersCSV     string
			reposCSV      string
			requireOwners bool
			wantErr       bool
			wantEmpty     bool
			wantOwners    []string
			wantRepos     []string
		}{
			{
				name:          "empty owners fails closed when required",
				ownersCSV:     "",
				requireOwners: true,
				wantErr:       true,
			},
			{
				name:          "whitespace and commas fail closed when required",
				ownersCSV:     " , , ",
				requireOwners: true,
				wantErr:       true,
			},
			{
				name:          "empty owners allowed when not required",
				ownersCSV:     "",
				requireOwners: false,
				wantEmpty:     true,
			},
			{
				name:          "invalid repo without slash fails",
				ownersCSV:     "rustatian",
				reposCSV:      "krakozhia",
				requireOwners: true,
				wantErr:       true,
			},
			{
				name:          "invalid repo with extra slash fails",
				ownersCSV:     "rustatian",
				reposCSV:      "rustatian/krakozhia/extra",
				requireOwners: true,
				wantErr:       true,
			},
			{
				name:          "mixed case owners and repos normalize and deduplicate",
				ownersCSV:     " Rustatian, rapira-rs, RUSTATIAN, RoadRunner-Server ",
				reposCSV:      " Rustatian/Krakozhia, rustatian/krakozhia, Rustatian/Infra ",
				requireOwners: true,
				wantEmpty:     false,
				wantOwners:    []string{"rapira-rs", "roadrunner-server", "rustatian"},
				wantRepos:     []string{"rustatian/infra", "rustatian/krakozhia"},
			},
			{
				name:          "repo entry for unlisted owner is stored without granting owner",
				ownersCSV:     "rapira-rs",
				reposCSV:      "other/krakozhia",
				requireOwners: true,
				wantEmpty:     false,
				wantOwners:    []string{"rapira-rs"},
				wantRepos:     []string{"other/krakozhia"},
			},
		}

		for _, tc := range tests {
			t.Run(tc.name, func(t *testing.T) {
				got, err := ParseAllowlist(tc.ownersCSV, tc.reposCSV, tc.requireOwners)
				if tc.wantErr {
					if err == nil {
						t.Fatalf("ParseAllowlist(%q, %q, %v) succeeded, want error", tc.ownersCSV, tc.reposCSV, tc.requireOwners)
					}
					return
				}
				if err != nil {
					t.Fatalf("ParseAllowlist(%q, %q, %v) unexpected error: %v", tc.ownersCSV, tc.reposCSV, tc.requireOwners, err)
				}
				if got.Empty() != tc.wantEmpty {
					t.Errorf("Empty() = %v, want %v", got.Empty(), tc.wantEmpty)
				}
				if !slices.Equal(got.Owners(), tc.wantOwners) {
					t.Errorf("Owners() = %v, want %v", got.Owners(), tc.wantOwners)
				}
				if !slices.Equal(got.Repos(), tc.wantRepos) {
					t.Errorf("Repos() = %v, want %v", got.Repos(), tc.wantRepos)
				}
			})
		}
	})

	t.Run("zero value fails closed", func(t *testing.T) {
		var zero Allowlist
		if !zero.Empty() {
			t.Errorf("zero Allowlist Empty() = false, want true")
		}
		if zero.AllowsOwner("rustatian") {
			t.Errorf("zero Allowlist AllowsOwner(rustatian) = true, want false")
		}
		if zero.AllowsRepo("rustatian/krakozhia") {
			t.Errorf("zero Allowlist AllowsRepo(rustatian/krakozhia) = true, want false")
		}
	})

	t.Run("per-owner repo narrowing and case-insensitive matching", func(t *testing.T) {
		allow, err := ParseAllowlist(
			"Rustatian, rapira-rs, RoadRunner-Server",
			"RUSTATIAN/Krakozhia, rustatian/infrastructure",
			true,
		)
		if err != nil {
			t.Fatalf("ParseAllowlist unexpected error: %v", err)
		}

		ownerTests := []struct {
			owner string
			want  bool
		}{
			{owner: "rustatian", want: true},
			{owner: "RUSTATIAN", want: true},
			{owner: " rapira-rs ", want: true},
			{owner: "roadrunner-server", want: true},
			{owner: "unknown", want: false},
			{owner: "", want: false},
		}
		for _, tc := range ownerTests {
			if got := allow.AllowsOwner(tc.owner); got != tc.want {
				t.Errorf("AllowsOwner(%q) = %v, want %v", tc.owner, got, tc.want)
			}
		}

		repoTests := []struct {
			fullName string
			want     bool
		}{
			{fullName: "rustatian/krakozhia", want: true},
			{fullName: "Rustatian/KRAKOZHIA", want: true},
			{fullName: "rustatian/infrastructure.git", want: true},
			{fullName: "rustatian/private-notes", want: false},
			{fullName: "rapira-rs/rapira", want: true},
			{fullName: "Rapira-RS/any-repo", want: true},
			{fullName: "roadrunner-server/roadrunner", want: true},
			{fullName: "unknown/krakozhia", want: false},
			{fullName: "unknown/rapira", want: false},
			{fullName: "krakozhia", want: false},
			{fullName: "", want: false},
			{fullName: "rustatian/krakozhia/extra", want: false},
		}
		for _, tc := range repoTests {
			if got := allow.AllowsRepo(tc.fullName); got != tc.want {
				t.Errorf("AllowsRepo(%q) = %v, want %v", tc.fullName, got, tc.want)
			}
		}
	})

	t.Run("unlisted owner in reposCSV never grants access", func(t *testing.T) {
		allow, err := ParseAllowlist("rapira-rs", "attacker/rapira", true)
		if err != nil {
			t.Fatalf("ParseAllowlist unexpected error: %v", err)
		}
		if allow.AllowsOwner("attacker") {
			t.Errorf("AllowsOwner(attacker) = true, want false")
		}
		if allow.AllowsRepo("attacker/rapira") {
			t.Errorf("AllowsRepo(attacker/rapira) = true, want false")
		}
		if !allow.AllowsRepo("rapira-rs/rapira") {
			t.Errorf("AllowsRepo(rapira-rs/rapira) = false, want true")
		}
	})
}
