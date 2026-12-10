// Package web embeds the built interactive code-review SPA assets.
package web

import "embed"

//go:embed all:dist
var DistFS embed.FS
