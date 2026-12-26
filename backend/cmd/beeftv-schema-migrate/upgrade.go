package main

import (
	"crypto/sha256"
	"errors"
	"fmt"
	"io"
	"net/url"
	"os"
	"path/filepath"
	"strings"

	"infinite-canvas/backend/internal/database"

	"gorm.io/gorm"
	"gorm.io/gorm/logger"
)

func noSidecars(path string) error {
	for _, suffix := range []string{"-journal", "-wal", "-shm"} {
		if _, err := os.Lstat(path + suffix); !errors.Is(err, os.ErrNotExist) {
			return errors.New("database has sidecar files; stop all writers and prepare a consistent offline backup first")
		}
	}
	return nil
}

func coldSource(name string) (string, error) {
	path, err := filepath.Abs(name)
	if err != nil {
		return "", errors.New("invalid source path")
	}
	st, err := os.Lstat(path)
	if err != nil || !st.Mode().IsRegular() || st.Size() == 0 {
		return "", errors.New("source must be an existing regular database file")
	}
	if err = noSidecars(path); err != nil {
		return "", err
	}
	return path, nil
}

func open(path string, readonly bool) (*gorm.DB, func() error, error) {
	file := filepath.ToSlash(path)
	if !strings.HasPrefix(file, "/") {
		file = "/" + file
	}
	u := url.URL{Scheme: "file", Path: file}
	q := u.Query()
	q.Set("mode", "rw")
	q.Set("_foreign_keys", "on")
	q.Set("_busy_timeout", "5000")
	if readonly {
		q.Set("mode", "ro")
		q.Set("immutable", "1")
		q.Set("_query_only", "1")
	} else {
		q.Set("_synchronous", "FULL")
		q.Set("_journal_mode", "DELETE")
	}
	u.RawQuery = q.Encode()
	db, err := database.Open(database.Config{Driver: "sqlite", DSN: u.String()})
	if err != nil {
		return nil, nil, errors.New("unable to open offline SQLite database")
	}
	conn, err := db.DB()
	if err != nil {
		return nil, nil, errors.New("SQLite connection unavailable")
	}
	if err = database.ConfigurePool(db); err != nil {
		conn.Close()
		return nil, nil, errors.New("invalid SQLite pool")
	}
	return db.Session(&gorm.Session{Logger: logger.Discard}), conn.Close, nil
}

func inspect(path string) (*database.MigrationInventory, error) {
	db, closeDB, err := open(path, true)
	if err != nil {
		return nil, err
	}
	defer closeDB()
	return database.InspectMigration(db)
}

func stageCopy(src, dst string) (string, error) {
	in, err := os.Open(src)
	if err != nil {
		return "", errors.New("cannot read cold database")
	}
	defer in.Close()
	hash := sha256.New()
	var writer io.Writer = hash
	var out *os.File
	if dst != "" {
		out, err = os.OpenFile(dst, os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0600)
		if err != nil {
			return "", errors.New("cannot create temporary database")
		}
		writer = io.MultiWriter(hash, out)
	}
	_, err = io.Copy(writer, in)
	if out != nil {
		syncErr, closeErr := out.Sync(), out.Close()
		if err == nil {
			err = errors.Join(syncErr, closeErr)
		}
	}
	if err != nil {
		return "", errors.New("cannot complete or sync cold database copy")
	}
	return fmt.Sprintf("%x", hash.Sum(nil)), nil
}

func migrateStage(path string, before *database.MigrationInventory) error {
	db, closeDB, err := open(path, false)
	if err != nil {
		return err
	}
	defer closeDB()
	if err = database.MigrateLocalSchema(db); err != nil {
		// Migration errors may contain SQL values. Return only the last committed version.
		status, _ := database.ReadSchemaStatus(db)
		return fmt.Errorf("Go schema migration failed after v%d; original database preserved", status.Current)
	}
	if err = database.RequireLocalSchema(db); err != nil {
		return errors.New("upgraded database failed the original Go schema checks")
	}
	return database.VerifyMigration(db, before)
}

func upgrade(src, dest string, before *database.MigrationInventory) (*database.MigrationInventory, error) {
	target, err := filepath.Abs(dest)
	if err != nil {
		return nil, errors.New("invalid destination")
	}
	if _, err = os.Lstat(target); !errors.Is(err, os.ErrNotExist) {
		return nil, errors.New("output must not exist")
	}
	if err = noSidecars(target); err != nil {
		return nil, err
	}
	staging, err := os.MkdirTemp(filepath.Dir(target), ".beeftv-migrate-")
	if err != nil {
		return nil, errors.New("cannot create private staging directory")
	}
	defer os.RemoveAll(staging)
	stage := filepath.Join(staging, "work.db")
	digest, err := stageCopy(src, stage)
	if err != nil {
		return nil, err
	}
	if err = migrateStage(stage, before); err != nil {
		return nil, err
	}
	if err = noSidecars(stage); err != nil {
		return nil, err
	}
	after, err := inspect(stage)
	if err != nil || after.Kind != "go_current" || !after.Ready {
		return nil, errors.New("upgraded copy failed read-only re-open")
	}
	last, err := stageCopy(src, "")
	if err != nil || last != digest || noSidecars(src) != nil {
		return nil, errors.New("source changed during migration; obtain a fresh offline backup")
	}
	// Link on the same volume atomically publishes the verified file without
	// replacing a competing destination. Partial copies never become visible.
	if noSidecars(target) != nil || os.Link(stage, target) != nil {
		return nil, errors.New("cannot publish the verified file; use a new path on a local volume supporting hard links")
	}
	return after, nil
}
