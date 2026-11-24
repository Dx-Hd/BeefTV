package model

import (
	"crypto/sha256"
	"encoding/json"
	"fmt"
	"strconv"
	"strings"
	"time"
)

func TeamImageReferenceSnapshot(keys []string) string {
	if len(keys) == 0 {
		return ""
	}
	raw, _ := json.Marshal(keys)
	digest := sha256.Sum256(raw)
	return fmt.Sprintf("%d:%x", len(keys), digest)
}

type TeamMediaReference struct {
	StorageKey string `json:"storageKey"`
}

type TeamMediaReferences struct {
	Images []TeamMediaReference `json:"referenceImages,omitempty"`
	Videos []TeamMediaReference `json:"referenceVideos,omitempty"`
	Audios []TeamMediaReference `json:"referenceAudios,omitempty"`
	Mask   *TeamMediaReference  `json:"mask,omitempty"`
}

func (r TeamMediaReferences) Snapshot() string {
	count := len(r.Images) + len(r.Videos) + len(r.Audios)
	if r.Mask != nil {
		count++
	}
	if count == 0 {
		return ""
	}
	raw, _ := json.Marshal(r)
	digest := sha256.Sum256(raw)
	return fmt.Sprintf("%d:%x", count, digest)
}

func TeamImageReferenceCount(snapshot string) int {
	count, digest, ok := strings.Cut(snapshot, ":")
	value, err := strconv.Atoi(count)
	if !ok || err != nil || value <= 0 || len(digest) != 64 {
		return 0
	}
	return value
}

type Team struct {
	ID          string    `json:"id" gorm:"primaryKey;size:36"`
	WorkspaceID string    `json:"-" gorm:"not null;index;size:36"`
	Name        string    `json:"name" gorm:"not null;size:80"`
	CreatedAt   time.Time `json:"createdAt"`
	UpdatedAt   time.Time `json:"updatedAt"`
}

type TeamMember struct {
	ID            string     `json:"id" gorm:"primaryKey;size:36"`
	TeamID        string     `json:"teamId" gorm:"not null;size:36;index;uniqueIndex:idx_dxtv_team_member_login,priority:1"`
	UserID        string     `json:"userId,omitempty" gorm:"size:36;index"`
	Login         string     `json:"login" gorm:"not null;size:80;uniqueIndex:idx_dxtv_team_member_login,priority:2"`
	DisplayName   string     `json:"displayName" gorm:"not null;size:80"`
	PasswordHash  string     `json:"-" gorm:"not null;size:100"`
	Role          string     `json:"role" gorm:"not null;size:20"`
	Active        bool       `json:"active" gorm:"not null"`
	LoginFailures int        `json:"-" gorm:"not null;default:0"`
	LockedUntil   *time.Time `json:"-"`
	CreatedAt     time.Time  `json:"createdAt"`
	UpdatedAt     time.Time  `json:"updatedAt"`
}

// TeamUser 是自助注册的全局账号；团队成员身份仍由 TeamMember 承载，UserID 把两者关联起来。
type TeamUser struct {
	ID            string     `json:"id" gorm:"primaryKey;size:36"`
	Login         string     `json:"login" gorm:"not null;size:80;uniqueIndex"`
	DisplayName   string     `json:"displayName" gorm:"not null;size:80"`
	PasswordHash  string     `json:"-" gorm:"not null;size:100"`
	Active        bool       `json:"active" gorm:"not null"`
	IsSuperAdmin  bool       `json:"isSuperAdmin" gorm:"-"`
	Permissions   []string   `json:"permissions" gorm:"-"`
	LoginFailures int        `json:"-" gorm:"not null;default:0"`
	LockedUntil   *time.Time `json:"-"`
	CreatedAt     time.Time  `json:"createdAt"`
	UpdatedAt     time.Time  `json:"updatedAt"`
}

type TeamUserSession struct {
	SecretHash string    `json:"-" gorm:"primaryKey;size:64"`
	UserID     string    `json:"-" gorm:"not null;index;size:36"`
	ExpiresAt  time.Time `json:"-" gorm:"not null"`
	CreatedAt  time.Time `json:"-"`
}

type TeamInvitation struct {
	ID         string     `json:"id" gorm:"primaryKey;size:36"`
	TeamID     string     `json:"teamId" gorm:"not null;index;size:36"`
	SecretHash string     `json:"-" gorm:"not null;uniqueIndex;size:64"`
	Role       string     `json:"role" gorm:"not null;size:20"`
	ExpiresAt  time.Time  `json:"expiresAt" gorm:"not null"`
	UsedAt     *time.Time `json:"usedAt,omitempty"`
	RevokedAt  *time.Time `json:"revokedAt,omitempty"`
	CreatedAt  time.Time  `json:"createdAt"`
}

type TeamSession struct {
	SecretHash string    `json:"-" gorm:"primaryKey;size:64"`
	MemberID   string    `json:"-" gorm:"not null;index;size:36"`
	ExpiresAt  time.Time `json:"-" gorm:"not null"`
	CreatedAt  time.Time `json:"-"`
}

type TeamGroup struct {
	ID        string    `json:"id" gorm:"primaryKey;size:36"`
	TeamID    string    `json:"teamId" gorm:"not null;index;size:36"`
	Name      string    `json:"name" gorm:"not null;size:80"`
	CreatedAt time.Time `json:"createdAt"`
	UpdatedAt time.Time `json:"updatedAt"`
}

type TeamGroupMember struct {
	GroupID  string `json:"groupId" gorm:"primaryKey;size:36"`
	MemberID string `json:"memberId" gorm:"primaryKey;size:36;index"`
}

type TeamSkillGrant struct {
	ID          string    `json:"id" gorm:"primaryKey;size:36"`
	TeamID      string    `json:"teamId" gorm:"not null;size:36;uniqueIndex:idx_team_skill_grant_scope,priority:1;index:idx_team_skill_grant_active,priority:1"`
	MemberID    string    `json:"memberId" gorm:"not null;size:36;uniqueIndex:idx_team_skill_grant_scope,priority:2;index:idx_team_skill_grant_active,priority:2"`
	SkillID     string    `json:"skillId" gorm:"not null;size:80;uniqueIndex:idx_team_skill_grant_scope,priority:3"`
	VersionID   string    `json:"versionId" gorm:"not null;size:36"`
	ContentHash string    `json:"contentHash" gorm:"not null;size:64"`
	Revision    int64     `json:"revision" gorm:"not null"`
	Active      bool      `json:"active" gorm:"not null;index:idx_team_skill_grant_active,priority:3"`
	UpdatedBy   string    `json:"updatedBy" gorm:"not null;size:36"`
	CreatedAt   time.Time `json:"createdAt"`
	UpdatedAt   time.Time `json:"updatedAt"`
}

func (TeamSkillGrant) TableName() string { return "team_skill_grants" }

type TeamPointAccount struct {
	TeamID    string    `json:"teamId" gorm:"primaryKey;size:36"`
	Balance   int64     `json:"balance" gorm:"not null"`
	UpdatedAt time.Time `json:"updatedAt"`
}

type TeamMemberPointLimit struct {
	MemberID  string `gorm:"primaryKey;size:36"`
	TeamID    string `gorm:"not null;index;size:36"`
	Limit     *int64 `gorm:"column:point_limit"`
	Revision  int64  `gorm:"not null"`
	CreatedAt time.Time
	UpdatedAt time.Time
}

func (Team) TableName() string                 { return "dxtv_teams" }
func (TeamUser) TableName() string             { return "dxtv_team_users" }
func (TeamUserSession) TableName() string      { return "dxtv_team_user_sessions" }
func (TeamMember) TableName() string           { return "dxtv_team_members" }
func (TeamInvitation) TableName() string       { return "dxtv_team_invitations" }
func (TeamSession) TableName() string          { return "dxtv_team_sessions" }
func (TeamGroup) TableName() string            { return "dxtv_team_groups" }
func (TeamGroupMember) TableName() string      { return "dxtv_team_group_members" }
func (TeamPointAccount) TableName() string     { return "dxtv_team_point_accounts" }
func (TeamMemberPointLimit) TableName() string { return "dxtv_team_member_point_limits" }
func (TeamPointEvent) TableName() string       { return "dxtv_team_point_events" }
func (TeamGenerationCharge) TableName() string { return "dxtv_team_generation_charges" }

type TeamGenerationCharge struct {
	ID                       string    `json:"id" gorm:"primaryKey;size:36"`
	TeamID                   string    `json:"teamId" gorm:"not null;size:36;index;uniqueIndex:idx_dxtv_team_generation_op,priority:1"`
	MemberID                 string    `json:"memberId" gorm:"not null;size:36"`
	OperationID              string    `json:"-" gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_generation_op,priority:2"`
	RequestHash              string    `json:"-" gorm:"not null;size:64"`
	CanvasID                 string    `json:"canvasId" gorm:"not null;size:80"`
	NodeID                   string    `json:"nodeId" gorm:"not null;size:80"`
	TaskID                   string    `json:"taskId" gorm:"not null;size:36;uniqueIndex"`
	RouteRun                 int       `json:"-" gorm:"not null"`
	Status                   string    `json:"status" gorm:"not null;size:24;index"`
	Kind                     string    `json:"kind" gorm:"not null;size:16;default:video"`
	ModelKey                 string    `json:"modelKey" gorm:"not null;size:240"`
	Resolution               string    `json:"resolution" gorm:"not null;size:40"`
	AspectRatio              string    `json:"aspectRatio,omitempty" gorm:"not null;size:16;default:''"`
	GenerateAudio            bool      `json:"generateAudio" gorm:"not null;default:false"`
	HasMask                  bool      `json:"hasMask,omitempty" gorm:"not null;default:false"`
	TransparentBackground    bool      `json:"transparentBackground,omitempty" gorm:"not null;default:false"`
	Quality                  string    `json:"quality,omitempty" gorm:"not null;size:40;default:''"`
	ImageReferenceSnapshot   string    `json:"-" gorm:"column:image_reference_key;not null;size:128;default:''"`
	MediaReferenceSnapshot   string    `json:"-" gorm:"not null;size:128;default:''"`
	MediaSkillProofHash      string    `json:"-" gorm:"not null;size:64;default:''"`
	MediaCharacterProofHash  string    `json:"-" gorm:"not null;size:64;default:''"`
	AudioVoice               string    `json:"audioVoice,omitempty" gorm:"not null;size:120;default:''"`
	AudioFormat              string    `json:"audioFormat,omitempty" gorm:"not null;size:16;default:''"`
	AudioSpeed               string    `json:"audioSpeed,omitempty" gorm:"not null;size:32;default:''"`
	AudioPitch               string    `json:"audioPitch,omitempty" gorm:"not null;size:32;default:''"`
	AudioVolume              string    `json:"audioVolume,omitempty" gorm:"not null;size:32;default:''"`
	TextCharacters           int64     `json:"textCharacters,omitempty" gorm:"not null;default:0"`
	PointsPerThousand        int64     `json:"pointsPerThousand,omitempty" gorm:"not null;default:0"`
	APICostMicrosPerThousand int64     `json:"-" gorm:"not null;default:0"`
	DurationMs               int64     `json:"durationMs" gorm:"not null"`
	Points                   int64     `json:"points" gorm:"not null"`
	PointsPerSecond          int64     `json:"pointsPerSecond" gorm:"not null"`
	APICostMicros            int64     `json:"-" gorm:"not null"`
	APICostMicrosPerSec      int64     `json:"-" gorm:"not null"`
	RateRevision             int64     `json:"rateRevision" gorm:"not null"`
	ConfigRevision           int64     `json:"configRevision" gorm:"not null"`
	CanvasRevision           int64     `json:"canvasRevision" gorm:"not null"`
	CreatedAt                time.Time `json:"createdAt"`
	UpdatedAt                time.Time `json:"updatedAt"`
}

type TeamPointEvent struct {
	MemberID       string    `json:"-" gorm:"size:36;default:''"`
	ChargeID       string    `json:"-" gorm:"size:36;default:''"`
	SourceEventID  string    `json:"-" gorm:"size:36;default:''"`
	CorrectedTotal *int64    `json:"-"`
	ID             string    `json:"id" gorm:"primaryKey;size:36"`
	TeamID         string    `json:"teamId" gorm:"not null;size:36;index;uniqueIndex:idx_dxtv_team_point_operation,priority:1"`
	OperationID    string    `json:"operationId" gorm:"not null;size:128;uniqueIndex:idx_dxtv_team_point_operation,priority:2"`
	ActorID        string    `json:"actorId" gorm:"not null;size:36"`
	Kind           string    `json:"kind" gorm:"not null;size:24"`
	Amount         int64     `json:"amount" gorm:"not null"`
	Note           string    `json:"note" gorm:"size:200"`
	CreatedAt      time.Time `json:"createdAt"`
}
