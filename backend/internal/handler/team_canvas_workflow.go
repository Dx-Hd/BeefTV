package handler

import (
	"net/http"
	"strconv"

	cw "infinite-canvas/backend/internal/canvasworkflow"
	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamWorkflowRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, generation *team.Generation, token func(*gin.Context) string) {
	var catalog team.WorkflowModelCatalog
	if generation != nil {
		catalog = generation
	}
	group.GET("/canvas-workflow-operations", func(c *gin.Context) {
		operations, err := workspace.WorkflowOperations(token(c), catalog)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"operations": operations})
	})
	group.POST("/canvas-workflows/validate", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 2<<20)
		var request struct {
			Definition       cw.Definition `json:"definition"`
			TemplateID       string        `json:"templateId"`
			TemplateRevision int           `json:"templateRevision"`
		}
		if c.ShouldBindJSON(&request) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		definition, err := workspace.PrepareWorkflow(token(c), request.Definition, request.TemplateID, request.TemplateRevision, catalog)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"valid": true, "definition": definition})
	})
	group.GET("/canvas-workflows", func(c *gin.Context) {
		workflows, err := workspace.Workflows(token(c))
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"workflows": workflows})
	})
	group.POST("/canvas-workflows", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 2<<20)
		var request cw.CreateRequest
		if c.ShouldBindJSON(&request) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.CreateWorkflow(token(c), request, catalog)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/canvas-workflows/:id", func(c *gin.Context) {
		result, err := workspace.Workflow(token(c), c.Param("id"), 0)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/canvas-workflows/:id/editor", func(c *gin.Context) {
		revision := 0
		if raw := c.Query("revision"); raw != "" {
			var err error
			revision, err = strconv.Atoi(raw)
			if err != nil || revision < 1 {
				failTeam(c, team.ErrInvalid)
				return
			}
		}
		workflow, err := workspace.Workflow(token(c), c.Param("id"), revision)
		if err != nil {
			failTeam(c, err)
			return
		}
		operations, err := workspace.WorkflowOperations(token(c), catalog)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, cw.Editor{Workflow: workflow, Operations: operations})
	})
	group.PUT("/canvas-workflows/:id", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 2<<20)
		var request cw.UpdateRequest
		if c.ShouldBindJSON(&request) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.UpdateWorkflow(token(c), c.Param("id"), request, catalog)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.DELETE("/canvas-workflows/:id", func(c *gin.Context) {
		if err := workspace.DeleteWorkflow(token(c), c.Param("id")); err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"id": c.Param("id")})
	})
}
