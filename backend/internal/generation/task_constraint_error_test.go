package generation

import (
	"strings"
	"testing"
)

func TestFirstFrameChannelErrorsSurvivePersistence(t *testing.T) {
	for _, code := range []string{"video_first_frame_ratio_unreadable", "video_first_frame_ratio_unsupported", "video_first_frame_ratio_mismatch", "视频画幅仅支持：[1:1]，当前传入 adaptive"} {
		f := ClassifyText(code)
		if f.Category != CategoryInvalidParams || f.Reason == "模型不接受当前参数" {
			t.Fatalf("unspecific error: %#v", f)
		}
		persisted := ClassifyText(f.UserMessage())
		if persisted.Reason != f.Reason || persisted.Action != f.Action {
			t.Fatalf("persistence lost copy: %#v", persisted)
		}
	}
}

func TestNestedTaskTypeConstraint(t *testing.T) {
	raw := `{"error":{"code":"upstream_error","message":"{\"code\":\"fail_to_fetch_task\",\"message\":\"InvalidParameter.TaskTypeConstraint: The parameter ratio specified in the request is not valid. For first-frame or first-last-frame generation, the output ratio follows the first-frame image\"}"}}`
	got := ClassifyText(raw)
	got.RequestID = "req_task_constraint_123"
	if got.Category != CategoryInvalidParams || got.Reason != "首尾帧模式的画面比例需跟随首帧" {
		t.Fatalf("unexpected classification: %#v", got)
	}
	readback := ClassifyText(got.UserMessage())
	if readback.Category != got.Category || readback.Reason != got.Reason || readback.RequestID != got.RequestID {
		t.Fatalf("persisted copy lost: %#v", readback)
	}
}

func TestInvalidMediaURLClassifiesPublicHTTPSRequirement(t *testing.T) {
	cases := []struct {
		name string
		raw  string
	}{
		{
			name: "direct upstream error",
			raw:  `{"code":"invalid_media_url","message":"reference image must be a valid public HTTPS URL or asset:// URI","data":null}`,
		},
		{
			name: "wrapped fail_to_fetch_task",
			raw:  `{"error":{"code":"fail_to_fetch_task","message":"status_code=400, {\"code\":\"invalid_media_url\",\"message\":\"reference image must be a valid public HTTPS URL or asset:// URI\",\"data\":null}"}}`,
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := ClassifyHTTP(400, "400 Bad Request", tc.raw)
			if got.Category != CategoryInvalidParams || got.Reason != "当前渠道要求可公开访问的 HTTPS 参考素材链接，不接受内嵌或无效地址" {
				t.Fatalf("unexpected classification: %#v", got)
			}
		})
	}
}

func TestWrappedFailToFetchTaskGatewayErrors(t *testing.T) {
	cases := []struct {
		name           string
		status         int
		statusText     string
		body           string
		wantCategory   FailureCategory
		wantCode       string
		wantMessageSub string
	}{
		{
			name:           "invalid_resolution",
			status:         400,
			statusText:     "400 Bad Request",
			body:           `{"code":"fail_to_fetch_task","data":null,"message":"{\"code\":\"invalid_resolution\",\"message\":\"resolution is not supported by the configured model\",\"data\":null}"}`,
			wantCategory:   CategoryInvalidParams,
			wantCode:       "invalid_resolution",
			wantMessageSub: "当前模型不支持所选清晰度",
		},
		{
			name:           "insufficient_user_quota",
			status:         403,
			statusText:     "403 Forbidden",
			body:           `{"code":"fail_to_fetch_task","data":null,"message":"{\"code\":\"insufficient_user_quota\",\"message\":\"预扣费额度失败, 用户剩余额度: ＄6.340000, 需要预扣费额度: ＄6.900000\",\"data\":null}"}`,
			wantCategory:   CategoryQuotaUser,
			wantCode:       "insufficient_user_quota",
			wantMessageSub: "额度不足",
		},
		{
			name:           "AUTHENTICATION_REQUIRED",
			status:         401,
			statusText:     "401 Unauthorized",
			body:           `{"code":"fail_to_fetch_task","data":null,"message":"{\"code\":\"AUTHENTICATION_REQUIRED\",\"message\":\"API key is invalid or revoked\",\"data\":null}"}`,
			wantCategory:   CategoryAuth,
			wantCode:       "AUTHENTICATION_REQUIRED",
			wantMessageSub: "鉴权失败",
		},
	}
	for _, tc := range cases {
		t.Run(tc.name, func(t *testing.T) {
			got := ClassifyHTTP(tc.status, tc.statusText, tc.body)
			if got.Category != tc.wantCategory || got.ProviderCode != tc.wantCode {
				t.Fatalf("ClassifyHTTP = %#v, want category=%s code=%s", got, tc.wantCategory, tc.wantCode)
			}
			if !strings.Contains(got.UserMessage(), tc.wantMessageSub) {
				t.Fatalf("UserMessage = %q, want substring %q", got.UserMessage(), tc.wantMessageSub)
			}
		})
	}
}
