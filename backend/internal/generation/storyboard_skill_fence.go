package generation

import "sync"

// StoryboardSkillFence holds the team send validator shared by worker runtimes.
type StoryboardSkillFence struct {
	mu        sync.RWMutex
	port      StoryboardSkillSendPort
	mediaPort TeamMediaSkillSendPort
}

func (f *StoryboardSkillFence) SetStoryboardSkillSendPort(port StoryboardSkillSendPort) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.port = port
}

func (f *StoryboardSkillFence) StoryboardSkillSendPort() StoryboardSkillSendPort {
	f.mu.RLock()
	defer f.mu.RUnlock()
	return f.port
}

func (f *StoryboardSkillFence) SetTeamMediaSkillSendPort(port TeamMediaSkillSendPort) {
	f.mu.Lock()
	defer f.mu.Unlock()
	f.mediaPort = port
}

func (f *StoryboardSkillFence) TeamMediaSkillSendPort() TeamMediaSkillSendPort {
	f.mu.RLock()
	defer f.mu.RUnlock()
	return f.mediaPort
}
