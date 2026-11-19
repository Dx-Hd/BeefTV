package transcription

import (
	"bytes"
	"context"
	"flag"
	"os"
	"os/exec"
	"strings"
	"testing"
	"time"
	"unsafe"

	"golang.org/x/sys/windows"
)

func TestTeamAudioSandboxChild(t *testing.T) {
	if len(flag.Args()) != 1 {
		return
	}
	switch flag.Args()[0] {
	case "sandbox-limits":
		var info windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION
		if err := windows.QueryInformationJobObject(0, windows.JobObjectExtendedLimitInformation, uintptr(unsafe.Pointer(&info)), uint32(unsafe.Sizeof(info)), nil); err != nil {
			t.Fatal(err)
		}
		want := uint32(windows.JOB_OBJECT_LIMIT_PROCESS_MEMORY | windows.JOB_OBJECT_LIMIT_JOB_MEMORY | windows.JOB_OBJECT_LIMIT_PROCESS_TIME | windows.JOB_OBJECT_LIMIT_ACTIVE_PROCESS | windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE)
		if info.BasicLimitInformation.LimitFlags&want != want || info.ProcessMemoryLimit != 768<<20 || info.JobMemoryLimit != 768<<20 || info.BasicLimitInformation.ActiveProcessLimit != 1 {
			t.Fatal("decoder did not enter the limited job")
		}
	case "sandbox-process":
		binary, err := os.Executable()
		if err != nil {
			t.Fatal(err)
		}
		if err := exec.Command(binary, "-test.run=^$").Run(); err == nil {
			t.Fatal("limited decoder started another process")
		}
	case "sandbox-timeout":
		for {
			time.Sleep(time.Second)
		}
	}
}

func TestTeamAudioSandboxEnforcesLimitsBeforeExecution(t *testing.T) {
	binary, err := os.Executable()
	if err != nil {
		t.Fatal(err)
	}
	args := []string{"-test.run=^TestTeamAudioSandboxChild$", "--", "sandbox-limits"}
	var output bytes.Buffer
	ctx, cancel := context.WithTimeout(context.Background(), 10*time.Second)
	defer cancel()
	if err := runTeamCloudDecoder(ctx, binary, args, strings.NewReader("fixture"), &output, t.TempDir()); err != nil {
		t.Fatalf("limited process failed: %v: %s", err, output.String())
	}
	if !strings.Contains(output.String(), "PASS") {
		t.Fatal("limited child did not finish")
	}
	var childOutput bytes.Buffer
	if err := runTeamCloudDecoder(ctx, binary, []string{"-test.run=^TestTeamAudioSandboxChild$", "--", "sandbox-process"}, strings.NewReader("fixture"), &childOutput, t.TempDir()); err != nil || !strings.Contains(childOutput.String(), "PASS") {
		t.Fatalf("decoder process limit failed: %v: %s", err, childOutput.String())
	}
	deadline, stop := context.WithTimeout(context.Background(), 300*time.Millisecond)
	defer stop()
	err = runTeamCloudDecoder(deadline, binary, []string{"-test.run=^TestTeamAudioSandboxChild$", "--", "sandbox-timeout"}, strings.NewReader("fixture"), &bytes.Buffer{}, t.TempDir())
	if err == nil || deadline.Err() == nil {
		t.Fatal("decoder timeout was not enforced")
	}
}
