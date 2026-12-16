// Package skills embeds repository-maintained agent skills shipped with the krakozhia binary.
package skills

import _ "embed"

// KrakozhiaSkillMD holds the canonical skills/krakozhia/SKILL.md bundled with krakozhia.
//
//go:embed krakozhia/SKILL.md
var KrakozhiaSkillMD string
