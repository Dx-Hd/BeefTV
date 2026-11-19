package repository

import (
	"path/filepath"
	"testing"

	"gorm.io/driver/sqlite"
	"gorm.io/gorm"
)

func TestImmediateTransactionWitnessIsBoundToItsLiveConnection(t *testing.T) {
	db, err := gorm.Open(sqlite.Open(filepath.Join(t.TempDir(), "transaction.db")), &gorm.Config{})
	if err != nil {
		t.Fatal(err)
	}
	sqlDB, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	defer sqlDB.Close()
	if IsAtomicTransaction(db) {
		t.Fatal("plain connection accepted as a transaction")
	}
	var saved *gorm.DB
	if err := withImmediateTransaction(db, func(tx *gorm.DB) error {
		saved = tx
		if !IsAtomicTransaction(tx) || !IsAtomicTransaction(tx.WithContext(tx.Statement.Context)) {
			t.Fatal("live immediate transaction rejected")
		}
		if IsAtomicTransaction(db.WithContext(tx.Statement.Context)) {
			t.Fatal("transaction context accepted on another connection")
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if IsAtomicTransaction(saved) {
		t.Fatal("completed immediate transaction remained valid")
	}
	if err := db.Transaction(func(tx *gorm.DB) error {
		if !IsAtomicTransaction(tx) {
			t.Fatal("GORM transaction rejected")
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}
