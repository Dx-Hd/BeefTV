package points

import "errors"

func (s *Service) Quotable(targets []Target) ([]bool, error) {
	result := make([]bool, len(targets))
	var videos *Rates
	var images *ImageRates
	var audios *AudioRates
	for i, target := range targets {
		var err error
		switch target.Kind {
		case "video":
			if !validResolution(normalizeResolution(target.Parameters["vquality"])) {
				err = ErrInvalid
				break
			}
			if videos == nil {
				value, loadErr := s.Load()
				if loadErr != nil {
					return nil, loadErr
				}
				videos = &value
			}
			_, err = quote(*videos, target)
		case "image":
			if images == nil {
				value, loadErr := s.LoadImageRates()
				if loadErr != nil {
					return nil, loadErr
				}
				images = &value
			}
			_, err = quoteImage(*images, target)
		case "audio":
			if !validAudioFormat(target.Parameters["audioFormat"]) {
				err = ErrInvalid
				break
			}
			if audios == nil {
				value, loadErr := s.LoadAudioRates()
				if loadErr != nil {
					return nil, loadErr
				}
				audios = &value
			}
			_, err = quoteAudio(*audios, target)
		default:
			err = ErrInvalid
		}
		if err != nil && !errors.Is(err, ErrInvalid) {
			return nil, err
		}
		result[i] = err == nil
	}
	return result, nil
}
