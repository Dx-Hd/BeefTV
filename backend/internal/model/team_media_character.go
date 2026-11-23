package model

// TeamMediaCharacterContext is private task evidence for a paid character
// reference expansion. The hash is anchored by the charge, and each emitted
// slot is also bound to the exact local bytes selected at admission.
type TeamMediaCharacterContext struct {
	ProofHash       string                        `json:"proofHash"`
	QuoteHash       string                        `json:"quoteHash"`
	SourcePrompt    string                        `json:"sourcePrompt"`
	EffectivePrompt string                        `json:"effectivePrompt"`
	References      []TeamMediaCharacterReference `json:"references"`
	CharacterNodes  []string                      `json:"characterNodes"`
	IncludeVoice    bool                          `json:"includeVoice,omitempty"`
	ImageCapacity   *int                          `json:"imageCapacity,omitempty"`
	Audio           *TeamCharacterAudioContext    `json:"audio,omitempty"`
}

type TeamCharacterAudioContext struct {
	Voice          string `json:"voice"`
	UsesSample     bool   `json:"usesSample"`
	CapabilityHash string `json:"capabilityHash"`
}

type TeamMediaCharacterReference struct {
	TeamVideoFirstFrameReference
	SHA256 string `json:"sha256"`
	Bytes  int64  `json:"bytes"`
	MIME   string `json:"mime"`
}
