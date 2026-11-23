package team

import (
	"bytes"
	"context"
	"encoding/base64"
	"encoding/binary"
	"encoding/json"
	"errors"
	"image"
	_ "image/jpeg"
	_ "image/png"
	"io"
	"math"
	"strings"

	"infinite-canvas/backend/internal/canvas"
	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/operations"

	"gorm.io/gorm"
)

const assistantInputBindingID = "__assistant_input_binding__"
const assistantImageLimit = 3 << 20

type AssistantAttachment struct {
	ResourceID string   `json:"resourceId"`
	Kind       string   `json:"kind"`
	Name       string   `json:"name"`
	MimeType   string   `json:"mimeType"`
	Bytes      int64    `json:"bytes"`
	Purpose    string   `json:"purpose"`
	Start      *float64 `json:"start,omitempty"`
	End        *float64 `json:"end,omitempty"`
	DurationMs *float64 `json:"durationMs,omitempty"`
	NodeID     string   `json:"nodeId,omitempty"`
	AssetID    string   `json:"assetId,omitempty"`
}

type AssistantReference struct {
	Kind string `json:"kind"`
	ID   string `json:"id"`
}

type assistantImageProof struct {
	MimeType string `json:"mimeType"`
	SHA256   string `json:"sha256"`
}

type assistantInputProof struct {
	SessionID   string                `json:"sessionId"`
	Attachments []AssistantAttachment `json:"attachments"`
	References  []AssistantReference  `json:"references"`
	Images      []assistantImageProof `json:"images"`
}

type AssistantImage struct {
	MimeType string `json:"mimeType"`
	Data     string `json:"data"`
}

func assistantWAV(data []byte, start, end *float64) ([]byte, error) {
	invalid := func() ([]byte, error) {
		return nil, operations.InvalidArg("team_audio_invalid", "请选择不超过 15 秒的 PCM WAV 音频或有效片段")
	}
	if len(data) < 44 || string(data[:4]) != "RIFF" || string(data[8:12]) != "WAVE" || uint64(binary.LittleEndian.Uint32(data[4:8]))+8 != uint64(len(data)) {
		return invalid()
	}
	var format, samples []byte
	for offset := 12; offset < len(data); {
		if offset+8 > len(data) {
			return invalid()
		}
		size := int(binary.LittleEndian.Uint32(data[offset+4 : offset+8]))
		begin := offset + 8
		if size > len(data)-begin {
			return invalid()
		}
		switch string(data[offset : offset+4]) {
		case "fmt ":
			if format != nil || size < 16 {
				return invalid()
			}
			format = data[begin : begin+size]
		case "data":
			if samples != nil {
				return invalid()
			}
			samples = data[begin : begin+size]
		}
		offset = begin + size + size%2
		if offset > len(data) {
			return invalid()
		}
	}
	if format == nil || len(samples) == 0 || binary.LittleEndian.Uint16(format[:2]) != 1 {
		return invalid()
	}
	channels := int(binary.LittleEndian.Uint16(format[2:4]))
	rate := int(binary.LittleEndian.Uint32(format[4:8]))
	byteRate := int(binary.LittleEndian.Uint32(format[8:12]))
	align := int(binary.LittleEndian.Uint16(format[12:14]))
	bits := int(binary.LittleEndian.Uint16(format[14:16]))
	if channels < 1 || channels > 2 || rate < 8000 || rate > 96000 || (bits != 8 && bits != 16 && bits != 24 && bits != 32) || align != channels*bits/8 || byteRate != rate*align || len(samples)%align != 0 {
		return invalid()
	}
	length := len(samples) / align
	from, to := 0.0, float64(length)/float64(rate)
	if start != nil {
		from = *start
	}
	if end != nil {
		to = *end
	} else if start != nil {
		return invalid()
	}
	if math.IsNaN(from) || math.IsInf(from, 0) || math.IsNaN(to) || math.IsInf(to, 0) || from < 0 || to <= from || to > float64(length)/float64(rate)+0.05 {
		return invalid()
	}
	first := int(math.Floor(from * float64(rate)))
	last := int(math.Min(float64(length), math.Ceil(to*float64(rate))))
	if first < 0 || first >= last || last-first > rate*15 {
		return invalid()
	}
	samples = samples[first*align : last*align]
	out := make([]byte, 44+len(samples)+len(samples)%2)
	copy(out[0:4], "RIFF")
	binary.LittleEndian.PutUint32(out[4:8], uint32(len(out)-8))
	copy(out[8:16], "WAVEfmt ")
	binary.LittleEndian.PutUint32(out[16:20], 16)
	copy(out[20:36], format[:16])
	copy(out[36:40], "data")
	binary.LittleEndian.PutUint32(out[40:44], uint32(len(samples)))
	copy(out[44:], samples)
	return out, nil
}

func assistantInputRecord(tx *gorm.DB, turnID string) (assistantInputProof, error) {
	var proof assistantInputProof
	operation, err := assistantOperationRecord(tx, turnID, assistantInputBindingID)
	if err != nil {
		return proof, err
	}
	receipt, err := assistantReceiptForOperation(tx, operation)
	if err != nil {
		return proof, err
	}
	if operation.Operation != "assistant.input.bind" || operation.ExpectedRevision != 0 || operation.PayloadHash != assistantDigest([]byte(receipt.ResultJSON)) || json.Unmarshal([]byte(receipt.ResultJSON), &proof) != nil || !assistantSessionIDPattern.MatchString(proof.SessionID) {
		return proof, operations.PreconditionFailed("team_input_corrupt", "助手素材绑定不可用", nil)
	}
	return proof, nil
}

func (s *AssistantCanvas) BindInput(ctx context.Context, token string, generator *Generation, sessionID, message string, attachments []AssistantAttachment, references []AssistantReference) ([]AssistantImage, error) {
	if generator == nil || len(attachments) > 8 || len(references) > 32 || !assistantSessionIDPattern.MatchString(sessionID) {
		return nil, ErrInvalid
	}
	if len(attachments) == 0 && len(references) == 0 {
		return nil, nil
	}
	binder, ok := generator.binder.(operations.TeamTextDomainBinder)
	if !ok || binder.Base == nil {
		return nil, ErrGenerationMode
	}
	images := []AssistantImage{}
	err := s.withTurn(ctx, token, false, true, func(tx *gorm.DB, _ *canvas.Service, member model.TeamMember, _ model.TeamAssistantTurn) error {
		if member.Role != RoleAdmin && member.Role != RoleEditor {
			return ErrForbidden
		}
		if err := assistantSessionBinding(tx, s.turnID, sessionID); err != nil {
			return err
		}
		domain := binder.Base.BindDomain(tx)
		opener, ok := domain.(operations.MediaSourceOpener)
		if !ok {
			return ErrGenerationMode
		}
		proof := assistantInputProof{SessionID: sessionID, Attachments: []AssistantAttachment{}, References: []AssistantReference{}, Images: []assistantImageProof{}}
		approvedAssets := map[string]bool{}
		total := 0
		for _, item := range attachments {
			if item.Kind != "image" && item.Kind != "audio" {
				return operations.InvalidArg("team_media_unsupported", "团队助手目前支持 PNG、JPEG 和 PCM WAV")
			}
			purposes := map[string]bool{"analysis": true}
			if item.Kind == "image" {
				for _, purpose := range []string{"character", "scene", "style", "first-frame", "last-frame"} {
					purposes[purpose] = true
				}
			} else {
				purposes["rhythm"], purposes["sound"] = true, true
			}
			if item.ResourceID == "" || len(item.Name) > 512 || !purposes[item.Purpose] || (item.Kind == "image" && (item.Start != nil || item.End != nil)) || (item.DurationMs != nil && (math.IsNaN(*item.DurationMs) || math.IsInf(*item.DurationMs, 0) || *item.DurationMs < 0)) {
				return ErrInvalid
			}
			mimeType, err := operations.ValidateMediaReference(domain, member.TeamID, s.canvasID, item.NodeID, item.AssetID, item.ResourceID)
			if err != nil {
				return err
			}
			if (item.Kind == "image" && mimeType != "image/png" && mimeType != "image/jpeg") || (item.Kind == "audio" && mimeType != "audio/wav" && mimeType != "audio/x-wav" && mimeType != "audio/wave" && mimeType != "audio/vnd.wave") {
				return operations.InvalidArg("team_media_unsupported", "团队助手目前支持 PNG、JPEG 和 PCM WAV")
			}
			resource, err := domain.OwnedReadyResource(member.TeamID, item.ResourceID)
			if err != nil {
				return err
			}
			if resource.Kind != item.Kind {
				return operations.InvalidArg("team_media_invalid", "素材类型与实际资源不一致")
			}
			if resource.Size <= 0 || resource.Size > assistantImageLimit || int64(total)+resource.Size > assistantImageLimit {
				return operations.InvalidArg("team_media_too_large", "团队助手每次素材总大小不能超过 3 MB")
			}
			reader, err := opener.OpenMediaResource(ctx, member.TeamID, item.ResourceID)
			if err != nil {
				return err
			}
			data, err := io.ReadAll(io.LimitReader(reader, assistantImageLimit+1))
			closeErr := reader.Close()
			if err != nil || closeErr != nil || len(data) != int(resource.Size) || len(data)+total > assistantImageLimit {
				return operations.PreconditionFailed("team_media_changed", "图片读取不完整，请重新选择", nil)
			}
			total += len(data)
			item.MimeType, item.Bytes = mimeType, resource.Size
			if item.Kind == "image" {
				config, format, err := image.DecodeConfig(bytes.NewReader(data))
				if err != nil || config.Width <= 0 || config.Height <= 0 || int64(config.Width)*int64(config.Height) > 32<<20 || (format != "png" && format != "jpeg") || mimeType != "image/"+format {
					return operations.InvalidArg("team_media_invalid", "图片格式无效，请选择有效的 PNG 或 JPEG")
				}
			} else {
				data, err = assistantWAV(data, item.Start, item.End)
				if err != nil {
					return err
				}
				mimeType = "audio/wav"
			}
			proof.Attachments = append(proof.Attachments, item)
			proof.Images = append(proof.Images, assistantImageProof{MimeType: mimeType, SHA256: assistantDigest(data)})
			images = append(images, AssistantImage{MimeType: mimeType, Data: base64.StdEncoding.EncodeToString(data)})
			if item.AssetID != "" {
				approvedAssets[item.AssetID] = true
			}
		}
		for _, ref := range references {
			if ref.Kind != "asset" || ref.ID == "" || (!approvedAssets[ref.ID] && !strings.Contains(message, "@[asset:"+ref.ID+"]")) {
				return ErrInvalid
			}
			if _, err := domain.OwnedAsset(member.TeamID, ref.ID); err != nil {
				return err
			}
			proof.References = append(proof.References, ref)
		}
		raw, err := json.Marshal(proof)
		if err != nil {
			return err
		}
		hash := assistantDigest(raw)
		existing, err := assistantOperationRecord(tx, s.turnID, assistantInputBindingID)
		if err == nil {
			saved, readErr := assistantInputRecord(tx, s.turnID)
			if readErr != nil {
				return readErr
			}
			if existing.PayloadHash != hash || saved.SessionID != sessionID {
				return operations.Conflict("team_input_changed", "本轮素材已变化，请重新发送", nil)
			}
			return nil
		}
		if !errors.Is(err, gorm.ErrRecordNotFound) {
			return err
		}
		operation := model.TeamAssistantOperation{TurnID: s.turnID, OperationID: assistantInputBindingID, Operation: "assistant.input.bind", PayloadHash: hash}
		if err := tx.Create(&operation).Error; err != nil {
			return err
		}
		return tx.Create(&model.TeamAssistantReceipt{TurnID: s.turnID, OperationID: assistantInputBindingID, Operation: operation.Operation, PayloadHash: hash, ResultJSON: string(raw)}).Error
	})
	return images, err
}

func assistantInputAllowsAsset(tx *gorm.DB, turnID, assetID string) (bool, error) {
	proof, err := assistantInputRecord(tx, turnID)
	if errors.Is(err, gorm.ErrRecordNotFound) {
		return false, nil
	}
	if err != nil {
		return false, err
	}
	for _, ref := range proof.References {
		if ref.Kind == "asset" && ref.ID == assetID {
			return true, nil
		}
	}
	for _, item := range proof.Attachments {
		if item.AssetID == assetID {
			return true, nil
		}
	}
	return false, nil
}

func assistantWireImage(raw json.RawMessage) (assistantImageProof, error) {
	var value struct {
		URL    string `json:"url"`
		Detail string `json:"detail,omitempty"`
	}
	if err := decodeTeamAssistantParams(raw, &value); err != nil || (value.Detail != "" && value.Detail != "auto" && value.Detail != "low" && value.Detail != "high") {
		return assistantImageProof{}, ErrInvalid
	}
	var mimeType string
	for _, kind := range []string{"image/png", "image/jpeg"} {
		prefix := "data:" + kind + ";base64,"
		if strings.HasPrefix(value.URL, prefix) {
			mimeType, value.URL = kind, strings.TrimPrefix(value.URL, prefix)
			break
		}
	}
	if mimeType == "" || len(value.URL) > base64.StdEncoding.EncodedLen(assistantImageLimit) {
		return assistantImageProof{}, ErrInvalid
	}
	data, err := base64.StdEncoding.Strict().DecodeString(value.URL)
	if err != nil || len(data) == 0 || len(data) > assistantImageLimit || base64.StdEncoding.EncodeToString(data) != value.URL {
		return assistantImageProof{}, ErrInvalid
	}
	return assistantImageProof{MimeType: mimeType, SHA256: assistantDigest(data)}, nil
}

func assistantWireAudio(raw json.RawMessage) (assistantImageProof, error) {
	var value struct {
		Data   string `json:"data"`
		Format string `json:"format"`
	}
	if err := decodeTeamAssistantParams(raw, &value); err != nil || value.Format != "wav" || len(value.Data) > base64.StdEncoding.EncodedLen(assistantImageLimit) {
		return assistantImageProof{}, ErrInvalid
	}
	data, err := base64.StdEncoding.Strict().DecodeString(value.Data)
	if err != nil || len(data) == 0 || len(data) > assistantImageLimit || base64.StdEncoding.EncodeToString(data) != value.Data {
		return assistantImageProof{}, ErrInvalid
	}
	return assistantImageProof{MimeType: "audio/wav", SHA256: assistantDigest(data)}, nil
}

func assistantWireImages(wire json.RawMessage) ([]assistantImageProof, error) {
	if len(wire) > 8<<20 {
		return nil, ErrInvalid
	}
	var payload struct {
		Messages []struct {
			Content json.RawMessage `json:"content"`
		} `json:"messages"`
	}
	if json.Unmarshal(wire, &payload) != nil {
		return nil, ErrInvalid
	}
	var images []assistantImageProof
	for _, message := range payload.Messages {
		var parts []map[string]json.RawMessage
		if json.Unmarshal(message.Content, &parts) != nil {
			continue
		}
		for _, part := range parts {
			var kind string
			if json.Unmarshal(part["type"], &kind) != nil {
				continue
			}
			var media assistantImageProof
			var err error
			switch kind {
			case "image_url":
				media, err = assistantWireImage(part["image_url"])
			case "input_audio":
				media, err = assistantWireAudio(part["input_audio"])
			default:
				continue
			}
			if err != nil {
				return nil, err
			}
			images = append(images, media)
		}
	}
	return images, nil
}

func (s *AssistantCanvas) authorizeAssistantImages(tx *gorm.DB, sessionID string, images []assistantImageProof) error {
	if len(images) == 0 {
		return nil
	}
	var turns []model.TeamAssistantTurn
	if err := tx.Where("team_id = ? AND member_id = ? AND canvas_id = ?", s.teamID, s.memberID, s.canvasID).Find(&turns).Error; err != nil {
		return err
	}
	allowed := map[assistantImageProof]bool{}
	for _, turn := range turns {
		if err := assistantSessionBinding(tx, turn.ID, sessionID); err != nil {
			continue
		}
		proof, err := assistantInputRecord(tx, turn.ID)
		if errors.Is(err, gorm.ErrRecordNotFound) {
			continue
		}
		if err != nil || proof.SessionID != sessionID {
			return operations.PreconditionFailed("team_input_corrupt", "助手素材绑定不可用", nil)
		}
		for _, image := range proof.Images {
			allowed[image] = true
		}
	}
	for _, image := range images {
		if !allowed[image] {
			return operations.PermissionDenied("team_media_scope_denied", "图片不属于当前助手对话")
		}
	}
	return nil
}
