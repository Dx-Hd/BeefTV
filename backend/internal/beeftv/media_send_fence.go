package beeftv

import (
	"context"
	"net/http"
)

type mediaSendCompletionKey struct{}

// AttachMediaSendCompletion ties a persisted send fence to this request.
func AttachMediaSendCompletion(req *http.Request, complete func(bool)) {
	*req = *req.WithContext(context.WithValue(req.Context(), mediaSendCompletionKey{}, complete))
}

func completeMediaSend(req *http.Request, notSent bool) {
	if complete, ok := req.Context().Value(mediaSendCompletionKey{}).(func(bool)); ok {
		complete(notSent)
	}
}
