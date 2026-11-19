package team

import (
	_ "embed"
	"encoding/json"
	"reflect"
	"sync"
)

//go:embed art_critique_contract.json
var artCritiqueContractJSON []byte

type artCritiqueCanonicalStage struct {
	System string          `json:"system"`
	Tool   json.RawMessage `json:"tool"`
}

var artCritiqueContractOnce sync.Once
var artCritiqueContract struct {
	Version string                               `json:"version"`
	Stages  map[string]artCritiqueCanonicalStage `json:"stages"`
}
var artCritiqueContractValid bool

func loadArtCritiqueContract() bool {
	artCritiqueContractOnce.Do(func() {
		if json.Unmarshal(artCritiqueContractJSON, &artCritiqueContract) != nil || artCritiqueContract.Version != "2026-08-v1" || len(artCritiqueContract.Stages) != len(artCritiqueStageOrder) {
			return
		}
		for _, name := range artCritiqueStageOrder {
			stage, ok := artCritiqueContract.Stages[name]
			if !ok || stage.System == "" {
				return
			}
			if _, err := artCritiqueParseTool(stage.Tool, name); err != nil {
				return
			}
		}
		artCritiqueContractValid = true
	})
	return artCritiqueContractValid
}

func validArtCritiqueContract(request ArtCritiqueStageRequest) bool {
	if !loadArtCritiqueContract() {
		return false
	}
	stage, ok := artCritiqueContract.Stages[request.Stage]
	if !ok || request.System != stage.System {
		return false
	}
	provided, err := artCritiqueValue(request.Tool)
	if err != nil {
		return false
	}
	expected, err := artCritiqueValue(stage.Tool)
	return err == nil && reflect.DeepEqual(provided, expected)
}
