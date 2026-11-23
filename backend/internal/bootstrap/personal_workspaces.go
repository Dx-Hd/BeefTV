package bootstrap

import (
	"context"
	"encoding/hex"
	"errors"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"sync"
	"time"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/outbound"
)

const (
	maxActivePersonalWorkspaces = 16
	personalWorkspaceIdleTTL    = 15 * time.Minute
)

type personalWorkspaceManager struct {
	mu       sync.Mutex
	root     string
	closed   bool
	runtimes map[string]*Runtime
	releases map[string]func()
	lastUsed map[string]time.Time
}

func newPersonalWorkspaceManager(dataDir string) *personalWorkspaceManager {
	return &personalWorkspaceManager{
		root:     filepath.Join(dataDir, "personal-workspaces"),
		runtimes: make(map[string]*Runtime),
		releases: make(map[string]func()),
		lastUsed: make(map[string]time.Time),
	}
}

func (m *personalWorkspaceManager) evictLocked(keepUserID string, now time.Time) {
	for id, runtime := range m.runtimes {
		if id == keepUserID {
			continue
		}
		if now.Sub(m.lastUsed[id]) >= personalWorkspaceIdleTTL {
			_ = runtime.Close(context.Background())
			if release := m.releases[id]; release != nil {
				release()
			}
			delete(m.runtimes, id)
			delete(m.releases, id)
			delete(m.lastUsed, id)
		}
	}
	if m.runtimes[keepUserID] == nil {
		for len(m.runtimes) >= maxActivePersonalWorkspaces {
			var oldestID string
			var oldestAt time.Time
			for id := range m.runtimes {
				if id == keepUserID {
					continue
				}
				usedAt := m.lastUsed[id]
				if oldestID == "" || usedAt.Before(oldestAt) {
					oldestID = id
					oldestAt = usedAt
				}
			}
			if oldestID == "" {
				break
			}
			_ = m.runtimes[oldestID].Close(context.Background())
			if release := m.releases[oldestID]; release != nil {
				release()
			}
			delete(m.runtimes, oldestID)
			delete(m.releases, oldestID)
			delete(m.lastUsed, oldestID)
		}
	}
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
	now := time.Now()
	m.evictLocked(user.ID, now)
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
	m.lastUsed[user.ID] = now
	childHost := "127.0.0.1"
	if parsed, parseErr := url.Parse(runtime.BaseURL()); parseErr == nil && parsed.Host != "" {
		childHost = parsed.Host
	}
	return http.HandlerFunc(func(w http.ResponseWriter, request *http.Request) {
		forwarded := request.Clone(outbound.WithPersonalEgress(request.Context()))
		forwarded.Header = request.Header.Clone()
		forwarded.Host = childHost
		forwarded.RemoteAddr = "127.0.0.1:0"
		// personal_web has already verified external account origin, cookie, and account binding;
		// strip Origin/Referer before dispatching to the internal loopback-only child runtime.
		for _, header := range []string{"Origin", "Referer", "Cookie", "X-Beeftv-Owner", "X-Beeftv-Client", "X-Beeftv-Agent-Token", "X-Beeftv-Agent-Turn"} {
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
