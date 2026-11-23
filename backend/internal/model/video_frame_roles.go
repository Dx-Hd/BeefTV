package model

func ValidVideoFrameRoles(roles string) bool {
	switch roles {
	case "first", "last", "middle", "first,last", "first,middle", "last,middle", "first,last,middle":
		return true
	default:
		return false
	}
}
