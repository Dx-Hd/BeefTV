package bootstrap

import (
	"context"
	"encoding/hex"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"sync"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/outbound"
)

type personalWorkspaceManager struct {
	mu       sync.Mutex
	root     string
	closed   bool
	runtimes map[string]*Runtime
	releases map[string]func()
}

func newPersonalWorkspaceManager(dataDir string) *personalWorkspaceManager {
	return &personalWorkspaceManager{root: filepath.Join(dataDir, "personal-workspaces"), runtimes: make(map[string]*Runtime), releases: make(map[string]func())}
}

func (m *personalWorkspaceManager) HandlerFor(user model.TeamUser) (http.Handler, error) {
	if len(user.ID) != 32 {
		return nil, errors.New("无效的个人账号")
	}
	if _, err := hex.DecodeString(user.ID); err != nil {
		return nil, errors.New("无效的个人账号")
	}
	m.mu.Lock()
	defer m.mu.Unlock()
	if m.closed {
		return nil, errors.New("个人工作区已关闭")
	}
	runtime := m.runtimes[user.ID]
	if runtime == nil {
		if err := os.MkdirAll(m.root, 0o700); err != nil {
			return nil, err
		}
		dir := filepath.Join(m.root, user.ID)
		if err := os.MkdirAll(dir, 0o700); err != nil {
			return nil, err
		}
		root, err := filepath.EvalSymlinks(m.root)
		if err != nil {
			return nil, err
		}
		dir, err = filepath.EvalSymlinks(dir)
		if err != nil {
			return nil, err
		}
		relative, err := filepath.Rel(root, dir)
		if err != nil || relative != user.ID {
			return nil, errors.New("个人工作区目录无效")
		}
		runtime, err = Open(context.Background(), Config{Profile: ProfileDesktop, DataDir: dir, ListenAddr: "127.0.0.1:0", AutoMigrate: true})
		if err != nil {
			return nil, err
		}
		runtime.personalChild = true
		owner, err := runtime.service.LocalWorkspaceOwner()
		if err != nil {
			_ = runtime.Close(context.Background())
			return nil, err
		}
		release := outbound.RestrictPersonalWorkspace(owner.ID)
		if err := runtime.Start(); err != nil {
			_ = runtime.Close(context.Background())
			release()
			return nil, err
		}
		m.runtimes[user.ID] = runtime
		m.releases[user.ID] = release
	}
	return http.HandlerFunc(func(w http.ResponseWriter, request *http.Request) {
		forwarded := request.Clone(outbound.WithPersonalEgress(request.Context()))
		forwarded.Header = request.Header.Clone()
		forwarded.RemoteAddr = "127.0.0.1:0"
		for _, header := range []string{"Cookie", "X-Beeftv-Owner", "X-Beeftv-Client", "X-Beeftv-Agent-Token", "X-Beeftv-Agent-Turn"} {
			forwarded.Header.Del(header)
		}
		forwarded.Header.Set("X-Desktop-Token", runtime.LaunchToken())
		forwarded.Header.Set("X-Beeftv-UI-Bootstrap", runtime.UIBootstrapToken())
		runtime.Handler().ServeHTTP(w, forwarded)
	}), nil
}

func (m *personalWorkspaceManager) Close(ctx context.Context) error {
	m.mu.Lock()
	m.closed = true
	runtimes := m.runtimes
	releases := m.releases
	m.mu.Unlock()
	var failures []error
	for id, runtime := range runtimes {
		if err := runtime.Close(ctx); err != nil {
			failures = append(failures, err)
		} else {
			releases[id]()
		}
	}
	return errors.Join(failures...)
}
