package mediaattempt

import (
	"errors"

	"infinite-canvas/backend/internal/model"
	"infinite-canvas/backend/internal/repository"

	"gorm.io/gorm"
)

// RetryValidator applies the existing image send fence in either read or
// transaction-bound task admission.
type RetryValidator struct{ Service *Service }

func (v RetryValidator) ValidateRetry(task *model.Task) error {
	if v.Service == nil {
		return errors.New("image retry validator is unavailable")
	}
	return v.Service.ValidateImageTaskRetry(task)
}

func (v RetryValidator) ValidateRetryTx(tx *gorm.DB, task *model.Task) error {
	if !repository.IsAtomicTransaction(tx) {
		return errors.New("image retry validation requires the admission transaction")
	}
	return New(Dependencies{Repository: repository.New(tx)}).ValidateImageTaskRetry(task)
}
