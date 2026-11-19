//go:build windows

package asset

import (
	"errors"
	"fmt"
	"os"

	"golang.org/x/sys/windows"
)

func canvasImportFileIdentity(file *os.File) (string, uint64, error) {
	var info windows.ByHandleFileInformation
	if err := windows.GetFileInformationByHandle(windows.Handle(file.Fd()), &info); err != nil {
		return "", 0, err
	}
	if info.VolumeSerialNumber == 0 || (info.FileIndexHigh == 0 && info.FileIndexLow == 0) {
		return "", 0, errors.New("无法确认文件唯一身份")
	}
	return fmt.Sprintf("win:%08x:%08x%08x", info.VolumeSerialNumber, info.FileIndexHigh, info.FileIndexLow), uint64(info.NumberOfLinks), nil
}
