package handler

import (
	"encoding/json"
	"io"
	"net/http"
	"strings"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func RegisterTeamSkillRoutes(group gin.IRouter, service *team.Generation) {
	token := func(c *gin.Context) string {
		value := strings.TrimSpace(c.GetHeader("Authorization"))
		if !strings.HasPrefix(value, "Bearer ") {
			return ""
		}
		return strings.TrimSpace(strings.TrimPrefix(value, "Bearer "))
	}
	decode := func(c *gin.Context, value any) bool {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		decoder := json.NewDecoder(c.Request.Body)
		decoder.DisallowUnknownFields()
		if decoder.Decode(value) != nil {
			failTeam(c, team.ErrInvalid)
			return false
		}
		if err := decoder.Decode(&struct{}{}); err != io.EOF {
			failTeam(c, team.ErrInvalid)
			return false
		}
		return true
	}
	group.GET("/skills/catalog", func(c *gin.Context) {
		items, err := service.TeamSkillCatalog(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"skills": items})
	})
	group.GET("/skills/candidates", func(c *gin.Context) {
		items, err := service.TeamSkillCandidates(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"skills": items})
	})
	group.GET("/skills/members/:memberId", func(c *gin.Context) {
		items, err := service.TeamMemberSkillGrants(token(c), c.Param("memberId"))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"skills": items})
	})
	group.POST("/skills/grants", func(c *gin.Context) {
		var request team.TeamSkillMutation
		if !decode(c, &request) {
			return
		}
		item, err := service.GrantTeamSkill(token(c), request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"skill": item})
	})
	group.POST("/skills/grants/revoke", func(c *gin.Context) {
		var request struct {
			MemberID         string `json:"memberId"`
			SkillID          string `json:"skillId"`
			ExpectedRevision int64  `json:"expectedRevision"`
		}
		if !decode(c, &request) {
			return
		}
		if err := service.RevokeTeamSkill(token(c), request.MemberID, request.SkillID, request.ExpectedRevision); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"revoked": true})
	})
}
