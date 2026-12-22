package server

import "github.com/modelcontextprotocol/go-sdk/mcp"

func (s *Server) newMCPServer() *mcp.Server {
	srv := mcp.NewServer(&mcp.Implementation{
		Name:    "krakozhia",
		Version: s.version,
	}, nil)
	if s.reviews != nil {
		s.reviews.RegisterMCPTools(srv)
	}
	return srv
}
