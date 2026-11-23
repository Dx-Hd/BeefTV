package team

import (
	"infinite-canvas/backend/internal/model"

	"gorm.io/gorm"
)

// AccountPointPrincipal binds the authenticated account to the server's workspace.
func AccountPointPrincipal(workspaceID, accountID string) Principal {
	if accountID == "" || workspaceID == "" {
		return Principal{}
	}
	return Principal{WorkspaceID: workspaceID, pointAccountID: accountID}
}

// pointAdministrator returns the audit actor. Recheck account authority in the ledger transaction.
func (p Principal) pointAdministrator(tx *gorm.DB) (string, error) {
	if p.WorkspaceID == "" || p.MemberID != "" {
		return "", ErrForbidden
	}
	if p.pointAccountID == "" {
		return p.WorkspaceID, nil
	}
	cfg, err := loadOrInitSystemPermissionConfig(tx)
	if err != nil {
		return "", err
	}
	if cfg.SuperAdminUserID != p.pointAccountID {
		return "", ErrForbidden
	}
	return p.pointAccountID, nil
}

func (s *Service) PointAdminTeams(actor Principal) ([]model.Team, error) {
	var teams []model.Team
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := actor.pointAdministrator(tx); err != nil {
			return err
		}
		var err error
		teams, err = New(tx).List(actor.WorkspaceID)
		return err
	})
	return teams, err
}

type PointAdministrationView struct {
	PointAccountView
	Members []model.TeamMember `json:"members"`
	Usage   []MemberPointUsage `json:"usage"`
}

func (s *Service) PointAdministration(teamID string, actor Principal) (PointAdministrationView, error) {
	var view PointAdministrationView
	err := s.db.Transaction(func(tx *gorm.DB) error {
		if _, err := actor.pointAdministrator(tx); err != nil {
			return err
		}
		scoped := New(tx)
		var err error
		if view.PointAccountView, err = scoped.PointAccount(teamID, actor); err != nil {
			return err
		}
		if view.Members, err = scoped.Members(teamID, actor); err != nil {
			return err
		}
		view.Usage, err = scoped.MemberPointUsage(teamID, actor)
		return err
	})
	return view, err
}
