package localcrypto

import (
	"bytes"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"testing"

	"infinite-canvas/backend/internal/privatefile"
)

func TestExistingWorkspaceKeyIsProtectedBeforeUse(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, ".settings-key")
	original := bytes.Repeat([]byte{42}, 32)
	if err := os.WriteFile(path, original, 0600); err != nil {
		t.Fatal(err)
	}
	if err := loosenTestKeyPermissions(path); err != nil {
		t.Fatal(err)
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if err = privatefile.Check(path, info); err == nil {
		t.Fatal("fixture should begin with loose permissions")
	}
	got, err := Key(dir)
	if err != nil || !bytes.Equal(got, original) {
		t.Fatalf("existing key changed during permission repair: %v", err)
	}
	info, err = os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if err = privatefile.Check(path, info); err != nil {
		t.Fatalf("existing key is not protected: %v", err)
	}
}

func TestFailedKeyProtectionLeavesNoPublishedFile(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, ".settings-key")
	rejected := errors.New("synthetic permission failure")
	_, err := createKey(path, func(file *os.File) error {
		info, statErr := file.Stat()
		if statErr != nil || info.Size() != 0 {
			t.Fatalf("unprotected temporary key already contains bytes: %v", statErr)
		}
		return rejected
	})
	if !errors.Is(err, rejected) {
		t.Fatalf("protection failure lost: %v", err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != 0 {
		t.Fatalf("failed creation left files: %v, %v", entries, err)
	}
	if key, err := Key(dir); err != nil || len(key) != 32 {
		t.Fatalf("retry failed: %v", err)
	}
}

func TestInvalidExistingKeyIsNotReplaced(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, ".settings-key")
	if err := os.WriteFile(path, nil, 0600); err != nil {
		t.Fatal(err)
	}
	if _, err := Key(dir); err == nil {
		t.Fatal("invalid key was accepted or replaced")
	}
	info, err := os.Stat(path)
	if err != nil || info.Size() != 0 {
		t.Fatalf("invalid key was changed: %v", err)
	}
}

func TestExistingKeyWinsPublicationRace(t *testing.T) {
	dir := t.TempDir()
	path := filepath.Join(dir, ".settings-key")
	original := bytes.Repeat([]byte{77}, 32)
	if err := os.WriteFile(path, original, 0600); err != nil {
		t.Fatal(err)
	}
	got, err := createKey(path, privatefile.Protect)
	if err != nil || !bytes.Equal(got, original) {
		t.Fatalf("existing key was replaced or lost: %v", err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != 1 || entries[0].Name() != ".settings-key" {
		t.Fatalf("temporary key was not removed: %v, %v", entries, err)
	}
}

func TestWorkspaceKeyConcurrentProcesses(t *testing.T) {
	if dir := os.Getenv("BEEFTV_SYNTHETIC_KEY_CHILD_DIR"); dir != "" {
		ciphertext, err := Encrypt(dir, "synthetic workspace value")
		if err != nil {
			t.Fatal(err)
		}
		if err = os.WriteFile(filepath.Join(dir, fmt.Sprintf("cipher-%d", os.Getpid())), []byte(ciphertext), 0600); err != nil {
			t.Fatal(err)
		}
		return
	}
	dir := t.TempDir()
	const processCount = 6
	commands := make([]*exec.Cmd, 0, processCount)
	for i := 0; i < processCount; i++ {
		command := exec.Command(os.Args[0], "-test.run=^TestWorkspaceKeyConcurrentProcesses$", "-test.count=1")
		command.Env = append(os.Environ(), "BEEFTV_SYNTHETIC_KEY_CHILD_DIR="+dir)
		if err := command.Start(); err != nil {
			t.Fatal(err)
		}
		commands = append(commands, command)
	}
	for _, command := range commands {
		if err := command.Wait(); err != nil {
			t.Fatalf("concurrent key creation failed: %v", err)
		}
	}
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != processCount+1 {
		t.Fatalf("unexpected workspace files: %v, %v", entries, err)
	}
	for _, entry := range entries {
		if entry.Name() == ".settings-key" {
			continue
		}
		ciphertext, err := os.ReadFile(filepath.Join(dir, entry.Name()))
		if err != nil {
			t.Fatal(err)
		}
		plain, err := Decrypt(dir, string(ciphertext))
		if err != nil || plain != "synthetic workspace value" {
			t.Fatalf("process used a different or incomplete key: %v", err)
		}
	}
}

func TestNewWorkspaceKeyIsPrivateAndStable(t *testing.T) {
	dir := t.TempDir()
	first, err := Key(dir)
	if err != nil {
		t.Fatal(err)
	}
	path := filepath.Join(dir, ".settings-key")
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := privatefile.Check(path, info); err != nil {
		t.Fatalf("workspace key is not private: %v", err)
	}
	second, err := Key(dir)
	if err != nil || len(first) != 32 || !bytes.Equal(first, second) {
		t.Fatal("workspace key was not retained")
	}
}
