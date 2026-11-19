package handler

import (
	"testing"

	"gorm.io/gorm"
)

func closeHandlerTestDB(t *testing.T, db *gorm.DB) {
	t.Helper()
	conn, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		if err := conn.Close(); err != nil {
			t.Errorf("close test database: %v", err)
		}
	})
}
