package skills

import (
	"archive/zip"
	"bytes"
	"io"
	"mime/multipart"
	"net/http/httptest"
	"testing"

	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

func TestTeamStoryboardSkillPrerequisitesUseBoundTeamState(t *testing.T) {
	service, db := agentSkillFixture(t)
	rawDB, err := db.DB()
	if err != nil {
		t.Fatal(err)
	}
	var archive bytes.Buffer
	zipWriter := zip.NewWriter(&archive)
	for name, text := range map[string]string{"SKILL.md": "# 分镜技能\n读取 references/story.md", "references/story.md": "合成技能参考"} {
		file, err := zipWriter.Create(name)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := io.WriteString(file, text); err != nil {
			t.Fatal(err)
		}
	}
	if err := zipWriter.Close(); err != nil {
		t.Fatal(err)
	}
	var body bytes.Buffer
	form := multipart.NewWriter(&body)
	file, err := form.CreateFormFile("file", "fixture.zip")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := file.Write(archive.Bytes()); err != nil {
		t.Fatal(err)
	}
	if err := form.Close(); err != nil {
		t.Fatal(err)
	}
	request := httptest.NewRequest("POST", "/skills/install", &body)
	request.Header.Set("Content-Type", form.FormDataContentType())
	if err := request.ParseMultipartForm(20 << 20); err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = request.MultipartForm.RemoveAll() })
	installed, err := service.InstallSkillUpload("team-one", "zip", request.MultipartForm.File["file"][0], SkillInstallRequest{IsPrivate: true})
	if err != nil {
		t.Fatal(err)
	}
	pin := Pin{SkillID: installed.SkillID, VersionID: installed.VersionID, ContentHash: installed.ContentHash}
	rawDB.SetMaxOpenConns(1)
	if err := db.Transaction(func(tx *gorm.DB) error {
		bound := service.WithRepo(repository.New(tx))
		if _, err := bound.AgentVersion("team-two", pin); err == nil {
			t.Fatal("foreign team read a private skill")
		}
		if _, err := bound.AgentVersion("member-one", pin); err == nil {
			t.Fatal("member identity reused a team installation")
		}
		entry, err := bound.AgentVersion("team-one", pin)
		if err != nil || entry.Instruction != "# 分镜技能\n读取 references/story.md" {
			t.Fatalf("team entry: %+v %v", entry, err)
		}
		reference, err := bound.AgentFile("team-one", pin, "references/story.md")
		if err != nil || reference.Content != "合成技能参考" {
			t.Fatalf("team file: %+v %v", reference, err)
		}
		bad := pin
		bad.ContentHash = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
		if _, err := bound.AgentVersion("team-one", bad); err == nil {
			t.Fatal("changed content hash accepted")
		}
		if _, err := bound.AgentFile("team-one", pin, "../SKILL.md"); err == nil {
			t.Fatal("unsafe package path accepted")
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
}
