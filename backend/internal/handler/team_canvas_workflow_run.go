package handler

import (
	"net/http"

	"infinite-canvas/backend/internal/team"

	"github.com/gin-gonic/gin"
)

func registerTeamWorkflowRunRoutes(group *gin.RouterGroup, workspace *team.CanvasWorkspace, generation *team.Generation, token func(*gin.Context) string) {
	group.POST("/canvas-workflows/:id/runs", func(c *gin.Context) {
		if generation == nil {
			failTeam(c, team.ErrGenerationMode)
			return
		}
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var request team.TeamWorkflowStart
		if c.ShouldBindJSON(&request) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.StartTeamWorkflowRun(token(c), c.Param("id"), request)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/canvas-workflow-runs", func(c *gin.Context) {
		result, err := workspace.FindTeamWorkflowRun(token(c), c.Query("canvasId"), c.Query("instanceId"), generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, gin.H{"run": result})
	})
	group.GET("/canvas-workflow-runs/:id", func(c *gin.Context) {
		result, err := workspace.GetTeamWorkflowRun(token(c), c.Param("id"), generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.GET("/canvas-workflow-runs/:id/quote", func(c *gin.Context) {
		result, err := workspace.QuoteTeamWorkflowRun(token(c), c.Param("id"), generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/canvas-workflow-runs/:id/confirm", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var request struct {
			CanvasRevision  *int64 `json:"canvasRevision"`
			ConfigRevision  *int64 `json:"configRevision"`
			RateRevision    *int64 `json:"rateRevision"`
			Points          *int64 `json:"points"`
			StepOperationID string `json:"stepOperationId"`
		}
		if c.ShouldBindJSON(&request) != nil || request.CanvasRevision == nil || request.ConfigRevision == nil || request.RateRevision == nil || request.Points == nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		confirmation := team.TeamWorkflowConfirmation{CanvasRevision: *request.CanvasRevision, ConfigRevision: *request.ConfigRevision, RateRevision: *request.RateRevision, Points: *request.Points, StepOperationID: request.StepOperationID}
		result, err := workspace.ConfirmTeamWorkflowRun(token(c), c.Param("id"), confirmation, generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/canvas-workflow-runs/:id/next", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 16<<10)
		var request struct {
			AfterStepOperationID string `json:"afterStepOperationId"`
		}
		if c.ShouldBindJSON(&request) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		result, err := workspace.PrepareNextTeamWorkflowStep(token(c), c.Param("id"), request.AfterStepOperationID)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/canvas-workflow-runs/:id/retry-step", func(c *gin.Context) {
		c.Request.Body = http.MaxBytesReader(c.Writer, c.Request.Body, 4096)
		var input struct {
			FailedTaskID string `json:"failedTaskId"`
		}
		if c.ShouldBindJSON(&input) != nil {
			failTeam(c, team.ErrInvalid)
			return
		}
		run, err := workspace.PrepareRetryTeamWorkflowStep(token(c), c.Param("id"), input.FailedTaskID, generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, run)
	})
	group.POST("/canvas-workflow-runs/:id/recover-delivery", func(c *gin.Context) {
		result, err := workspace.RecoverTeamWorkflowDelivery(c.Request.Context(), token(c), c.Param("id"), generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
	group.POST("/canvas-workflow-runs/:id/cancel", func(c *gin.Context) {
		result, err := workspace.CancelTeamWorkflowRun(c.Request.Context(), token(c), c.Param("id"), generation)
		if err != nil {
			failTeam(c, err)
			return
		}
		ok(c, result)
	})
}
