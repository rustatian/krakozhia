package store

import (
	"context"
	"errors"
)

// ErrNotFound is returned when a requested record does not exist.
var ErrNotFound = errors.New("not found")

// ErrInvalidInput is returned when caller-supplied parameters violate domain constraints.
var ErrInvalidInput = errors.New("invalid input")

// ErrConflict is returned when an optimistic concurrency check fails.
var ErrConflict = errors.New("conflict")

// StoreStats reports row counts for the review store.
type StoreStats struct {
	Reviews int `json:"reviews"`
}

// Stats returns review counts from PostgreSQL.
func (s *Store) Stats(ctx context.Context) (StoreStats, error) {
	var st StoreStats
	if err := s.pool.QueryRow(ctx, `SELECT COUNT(*) FROM reviews`).Scan(&st.Reviews); err != nil {
		return StoreStats{}, err
	}
	return st, nil
}
