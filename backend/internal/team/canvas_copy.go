package team

import (
	"bytes"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"io"
	"net/http"
	"regexp"
	"strings"
	"unicode/utf8"

	"infinite-canvas/backend/internal/kernel"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

const CanvasCopyMaxBodyBytes = 1 << 20

var canvasCopyOperationPattern = regexp.MustCompile(`^[A-Za-z0-9._:-]{1,128}$`)

type CanvasCopyDrawingRequest struct {
	DrawingID string `json:"drawingId"`
	Revision  int64  `json:"revision"`
}

type CanvasCopyRequest struct {
	SourceCanvasID string                     `json:"sourceCanvasId"`
	SourceRevision int64                      `json:"sourceRevision"`
	Drawings       []CanvasCopyDrawingRequest `json:"drawings"`
}

type CanvasCopyDrawingReceipt struct {
	SourceDrawingID string `json:"sourceDrawingId"`
	SourceRevision  int64  `json:"sourceRevision"`
	DrawingID       string `json:"drawingId"`
	Revision        int64  `json:"revision"`
	SnapshotHash    string `json:"snapshotHash"`
}

type CanvasCopyResult struct {
	OperationID    string                     `json:"operationId"`
	RequestHash    string                     `json:"requestHash"`
	SourceCanvasID string                     `json:"sourceCanvasId"`
	SourceRevision int64                      `json:"sourceRevision"`
	CanvasID       string                     `json:"canvasId"`
	CanvasRevision int64                      `json:"canvasRevision"`
	Drawings       []CanvasCopyDrawingReceipt `json:"drawings"`
}

func canvasCopyUniqueJSON(raw []byte) bool {
	decoder := json.NewDecoder(bytes.NewReader(raw))
	var readValue func() error
	readValue = func() error {
		token, err := decoder.Token()
		if err != nil {
			return err
		}
		delimiter, ok := token.(json.Delim)
		if !ok {
			return nil
		}
		if delimiter != '{' && delimiter != '[' {
			return ErrInvalid
		}
		seen := map[string]bool{}
		for decoder.More() {
			if delimiter == '{' {
				key, err := decoder.Token()
				if err != nil {
					return err
				}
				name, ok := key.(string)
				if !ok || seen[strings.ToLower(name)] {
					return ErrInvalid
				}
				seen[strings.ToLower(name)] = true
			}
			if err := readValue(); err != nil {
				return err
			}
		}
		_, err = decoder.Token()
		return err
	}
	if err := readValue(); err != nil {
		return false
	}
	_, err := decoder.Token()
	return errors.Is(err, io.EOF)
}

func parseCanvasCopyRequest(raw []byte) (CanvasCopyRequest, string, error) {
	var request CanvasCopyRequest
	if len(raw) == 0 || len(raw) > CanvasCopyMaxBodyBytes || !canvasCopyUniqueJSON(raw) {
		return request, "", ErrInvalid
	}
	decoder := json.NewDecoder(bytes.NewReader(raw))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(&request); err != nil {
		return request, "", ErrInvalid
	}
	if err := decoder.Decode(new(any)); !errors.Is(err, io.EOF) {
		return request, "", ErrInvalid
	}
	if request.SourceCanvasID == "" || request.SourceCanvasID != strings.TrimSpace(request.SourceCanvasID) || utf8.RuneCountInString(request.SourceCanvasID) > 80 || request.SourceRevision < 1 || request.SourceRevision >= 9007199254740991 || len(request.Drawings) == 0 {
		return request, "", ErrInvalid
	}
	seen := map[string]bool{}
	for _, drawing := range request.Drawings {
		if drawing.DrawingID == "" || drawing.DrawingID != strings.TrimSpace(drawing.DrawingID) || utf8.RuneCountInString(drawing.DrawingID) > 80 || drawing.Revision < 1 || drawing.Revision >= 9007199254740991 || seen[drawing.DrawingID] {
			return request, "", ErrInvalid
		}
		seen[drawing.DrawingID] = true
	}
	digest := sha256.Sum256(raw)
	return request, hex.EncodeToString(digest[:]), nil
}

func canvasCopyReceipt(row model.TeamCanvasCopyReceipt) (CanvasCopyResult, error) {
	var result CanvasCopyResult
	if json.Unmarshal([]byte(row.ResultJSON), &result) != nil || result.OperationID != row.OperationID || result.RequestHash != row.RequestHash || result.SourceCanvasID != row.SourceCanvasID || result.CanvasID != row.TargetCanvasID || result.SourceRevision < 1 || result.CanvasRevision < 1 || len(result.Drawings) == 0 {
		return CanvasCopyResult{}, kernel.NewAppError(http.StatusConflict, "画布复制回执无效，请联系管理员核对")
	}
	return result, nil
}

func (s *CanvasWorkspace) CanvasCopyStatus(token, operationID string) (CanvasCopyResult, error) {
	if !canvasCopyOperationPattern.MatchString(operationID) {
		return CanvasCopyResult{}, ErrInvalid
	}
	var result CanvasCopyResult
	err := s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		var row model.TeamCanvasCopyReceipt
		if err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&row).Error; err != nil {
			return err
		}
		var err error
		result, err = canvasCopyReceipt(row)
		return err
	})
	return result, err
}

func (s *CanvasWorkspace) CopyCanvasWithDrawings(token, operationID string, raw []byte) (CanvasCopyResult, error) {
	if !canvasCopyOperationPattern.MatchString(operationID) {
		return CanvasCopyResult{}, ErrInvalid
	}
	request, hash, err := parseCanvasCopyRequest(raw)
	if err != nil {
		return CanvasCopyResult{}, err
	}
	var result CanvasCopyResult
	err = s.scopedDB(token, true, func(tx *gorm.DB, member model.TeamMember) error {
		findPrior := func() (bool, error) {
			var prior model.TeamCanvasCopyReceipt
			err := tx.Where("team_id = ? AND member_id = ? AND operation_id = ?", member.TeamID, member.ID, operationID).First(&prior).Error
			if errors.Is(err, gorm.ErrRecordNotFound) {
				return false, nil
			}
			if err != nil {
				return false, err
			}
			if prior.RequestHash != hash {
				return true, kernel.NewAppError(http.StatusConflict, "画布复制操作编号已用于其他请求")
			}
			result, err = canvasCopyReceipt(prior)
			return true, err
		}
		if found, err := findPrior(); found || err != nil {
			return err
		}
		var source model.CanvasProject
		if err := tx.First(&source, "id = ? AND user_id = ?", request.SourceCanvasID, member.TeamID).Error; err != nil {
			return err
		}
		if source.Revision != request.SourceRevision {
			if found, err := findPrior(); found || err != nil {
				return err
			}
			if source.Revision > request.SourceRevision {
				return canvasCopySourceChanged("源画布已变化，请重新保存后复制")
			}
			return canvasCopyConflict("源画布版本无效，请先同步画布")
		}
		locked := tx.Model(&model.CanvasProject{}).Where("id = ? AND user_id = ? AND revision = ?", source.ID, member.TeamID, request.SourceRevision).UpdateColumn("revision", gorm.Expr("revision"))
		if locked.Error != nil {
			return locked.Error
		}
		if locked.RowsAffected != 1 {
			return canvasCopyConflict("源画布已变化，请重新保存后复制")
		}
		if found, err := findPrior(); found || err != nil {
			return err
		}
		service := s.canvas.WithRepository(repository.New(tx))
		sourceDocument, err := service.UserCanvasProject(member.TeamID, source.ID)
		if err != nil {
			return err
		}
		targetID := "team-copy-" + kernel.NewID()
		document, drawings, err := prepareCanvasDrawingCopy(tx, service, member.TeamID, request, targetID, sourceDocument)
		if err != nil {
			return err
		}
		nodes, err := json.Marshal(document["nodes"])
		if err != nil {
			return err
		}
		if err := ValidateArtCritiqueCanvasNodes(nil, nodes); err != nil {
			return err
		}
		encoded, err := json.Marshal(document)
		if err != nil {
			return err
		}
		created, err := service.UpsertUserCanvasProject(member.TeamID, encoded)
		if err != nil {
			return err
		}
		result = CanvasCopyResult{OperationID: operationID, RequestHash: hash, SourceCanvasID: source.ID, SourceRevision: request.SourceRevision, CanvasID: targetID, Drawings: make([]CanvasCopyDrawingReceipt, 0, len(drawings))}
		for _, drawing := range drawings {
			payload := map[string]any{"drawingId": drawing.targetID, "engine": drawing.source.Engine, "revision": 0, "snapshot": drawing.source.Snapshot, "shapeCount": drawing.source.ShapeCount, "pageCount": drawing.source.PageCount, "previewResourceId": drawing.source.PreviewResourceID}
			if drawing.source.Render != nil {
				payload["render"] = drawing.source.Render
			}
			drawingRaw, err := json.Marshal(payload)
			if err != nil {
				return err
			}
			saved, err := service.UpsertUserCanvasDrawing(member.TeamID, targetID, drawing.targetID, drawingRaw)
			if err != nil {
				return err
			}
			if saved.DrawingID != drawing.targetID || saved.Revision != 1 || saved.Engine != drawing.source.Engine || saved.ShapeCount != drawing.source.ShapeCount || saved.PageCount != drawing.source.PageCount || !sameCanvasCopyJSON(saved.Snapshot, drawing.source.Snapshot) || saved.PreviewResourceID != drawing.source.PreviewResourceID || !sameCanvasCopyValue(saved.Render, drawing.source.Render) {
				return kernel.NewAppError(http.StatusConflict, "复制绘图回执不一致")
			}
			if err := updateCanvasCopyDrawingSummary(document, drawing.targetID, saved); err != nil {
				return err
			}
			digest, err := canvasCopyJSONHash(saved.Snapshot)
			if err != nil {
				return err
			}
			result.Drawings = append(result.Drawings, CanvasCopyDrawingReceipt{SourceDrawingID: drawing.source.DrawingID, SourceRevision: drawing.source.Revision, DrawingID: saved.DrawingID, Revision: saved.Revision, SnapshotHash: digest})
		}
		document["revision"] = created.Revision
		encoded, err = json.Marshal(document)
		if err != nil {
			return err
		}
		updated, err := service.UpsertUserCanvasProject(member.TeamID, encoded)
		if err != nil {
			return err
		}
		result.CanvasRevision = updated.Revision
		readback, err := service.UserCanvasProject(member.TeamID, targetID)
		if err != nil {
			return err
		}
		if err := verifyCanvasCopyDocument(document, readback); err != nil {
			return err
		}
		for _, drawing := range drawings {
			saved, err := service.UserCanvasDrawing(member.TeamID, targetID, drawing.targetID)
			if err != nil || saved.Revision != 1 || !sameCanvasCopyJSON(saved.Snapshot, drawing.source.Snapshot) || saved.PreviewResourceID != drawing.source.PreviewResourceID || !sameCanvasCopyValue(saved.Render, drawing.source.Render) {
				return kernel.NewAppError(http.StatusConflict, "复制绘图读回不一致")
			}
		}
		output, err := json.Marshal(result)
		if err != nil {
			return err
		}
		return tx.Create(&model.TeamCanvasCopyReceipt{ID: kernel.NewID(), TeamID: member.TeamID, MemberID: member.ID, OperationID: operationID, RequestHash: hash, SourceCanvasID: source.ID, TargetCanvasID: targetID, ResultJSON: string(output)}).Error
	})
	return result, err
}
