package operations

import (
	"errors"

	"infinite-canvas/backend/internal/repository"
	"infinite-canvas/backend/internal/skills"
)

func (d *teamTextDomain) TeamStoryboardSkillService() (*skills.Service, error) {
	host, ok := d.binder.Base.(interface{ SkillsDomain() *skills.Service })
	if !ok || d.tx == nil || host.SkillsDomain() == nil {
		return nil, errors.New("团队技能服务不可用")
	}
	return host.SkillsDomain().WithRepo(repository.New(d.tx)), nil
}
