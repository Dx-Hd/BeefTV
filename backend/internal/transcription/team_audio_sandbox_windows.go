package transcription

import (
	"context"
	"io"
	"os"
	"os/exec"
	"unsafe"

	"infinite-canvas/backend/internal/mediatools"

	"golang.org/x/sys/windows"
)

func runTeamCloudDecoder(ctx context.Context, binary string, args []string, input io.Reader, output io.Writer, tempDir string) error {
	job, err := windows.CreateJobObject(nil, nil)
	if err != nil {
		return ErrTeamCloudSandboxUnavailable
	}
	defer windows.CloseHandle(job)
	limits := windows.JOBOBJECT_EXTENDED_LIMIT_INFORMATION{}
	limits.BasicLimitInformation.LimitFlags = windows.JOB_OBJECT_LIMIT_PROCESS_MEMORY | windows.JOB_OBJECT_LIMIT_JOB_MEMORY | windows.JOB_OBJECT_LIMIT_PROCESS_TIME | windows.JOB_OBJECT_LIMIT_ACTIVE_PROCESS | windows.JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
	limits.BasicLimitInformation.PerProcessUserTimeLimit = 60 * 10000000
	limits.BasicLimitInformation.ActiveProcessLimit = 1
	limits.ProcessMemoryLimit = 768 << 20
	limits.JobMemoryLimit = 768 << 20
	if _, err := windows.SetInformationJobObject(job, windows.JobObjectExtendedLimitInformation, uintptr(unsafe.Pointer(&limits)), uint32(unsafe.Sizeof(limits))); err != nil {
		return ErrTeamCloudSandboxUnavailable
	}
	cmd := exec.CommandContext(ctx, binary, args...)
	mediatools.HideConsole(cmd)
	cmd.SysProcAttr.CreationFlags |= windows.CREATE_SUSPENDED
	cmd.Stdin, cmd.Stdout, cmd.Stderr = input, output, io.Discard
	cmd.Env = []string{"SystemRoot=" + os.Getenv("SystemRoot"), "TEMP=" + tempDir, "TMP=" + tempDir, "TMPDIR=" + tempDir}
	if err := cmd.Start(); err != nil {
		return err
	}
	abort := func() {
		_ = cmd.Process.Kill()
		_ = cmd.Wait()
	}
	process, err := windows.OpenProcess(windows.PROCESS_SET_QUOTA|windows.PROCESS_TERMINATE|windows.PROCESS_SUSPEND_RESUME|windows.PROCESS_QUERY_INFORMATION, false, uint32(cmd.Process.Pid))
	if err != nil {
		abort()
		return ErrTeamCloudSandboxUnavailable
	}
	defer windows.CloseHandle(process)
	if err := windows.AssignProcessToJobObject(job, process); err != nil {
		abort()
		return ErrTeamCloudSandboxUnavailable
	}
	resume := windows.NewLazySystemDLL("ntdll.dll").NewProc("NtResumeProcess")
	status, _, _ := resume.Call(uintptr(process))
	if status != 0 {
		abort()
		return ErrTeamCloudSandboxUnavailable
	}
	return cmd.Wait()
}
