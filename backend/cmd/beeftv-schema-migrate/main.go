// Command beeftv-schema-migrate upgrades a cold, private copy of a local Go workspace.
// It never starts the application, model workers or a web listener.
package main

import (
	"encoding/json"
	"errors"
	"flag"
	"fmt"
	"io"
	"os"
	"runtime"

	"infinite-canvas/backend/internal/database"
)

type report struct {
	Tool     string                       `json:"tool"`
	Version  int64                        `json:"version"`
	Platform string                       `json:"platform,omitempty"`
	Before   *database.MigrationInventory `json:"before,omitempty"`
	After    *database.MigrationInventory `json:"after,omitempty"`
	Error    string                       `json:"error,omitempty"`
}

func run(args []string) (out report, err error) {
	out = report{Tool: "beeftv-schema-migrate", Version: database.CurrentSchemaVersion, Platform: runtime.GOOS + "-" + runtime.GOARCH}
	options := flag.NewFlagSet(out.Tool, flag.ContinueOnError)
	options.SetOutput(io.Discard)
	source := options.String("source", "", "path to a stopped SQLite workspace file")
	dest := options.String("output", "", "new database file in a private staging directory")
	inspectOnly := options.Bool("inspect", false, "inspect a cold database without writing")
	version := options.Bool("version", false, "show migration target")
	usage := errors.New("use --version, --inspect --source <db>, or --source <cold-db> --output <new-db>")
	if options.Parse(args) != nil || options.NArg() != 0 {
		return out, usage
	}
	if *version {
		if len(args) != 1 {
			return out, usage
		}
		return out, nil
	}
	if *source == "" || *inspectOnly != (*dest == "") {
		return out, usage
	}
	path, err := coldSource(*source)
	if err != nil {
		return out, err
	}
	before, err := inspect(path)
	if err != nil {
		return out, err
	}
	out.Before = before
	if *inspectOnly {
		return out, nil
	}
	if before.Kind != "go_legacy" && before.Kind != "go_current" {
		return out, fmt.Errorf("cannot migrate database of kind %s", before.Kind)
	}
	out.After, err = upgrade(path, *dest, before)
	return out, err
}

func main() {
	out, err := run(os.Args[1:])
	if err != nil {
		out.Error = err.Error()
	}
	if json.NewEncoder(os.Stdout).Encode(out) != nil || err != nil {
		os.Exit(1)
	}
}
