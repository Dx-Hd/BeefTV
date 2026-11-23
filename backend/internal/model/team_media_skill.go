package model

// TeamMediaSkillContext binds a task to the skill selection confirmed at quotation.
// It is stored with the private task input and encrypted recovery request.
type TeamMediaSkillContext struct {
	SourcePrompt    string `json:"sourcePrompt"`
	EffectivePrompt string `json:"effectivePrompt"`
	ProofHash       string `json:"proofHash"`
}
