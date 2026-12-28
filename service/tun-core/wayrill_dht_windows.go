package tun

import (
	"bytes"
	"strconv"
)

// Use only outgoing BEP 5 peer queries. Local replies, pings, and opaque
// packet contents are not evidence for an encrypted TCP connection.
func isPeerQuery(p []byte) bool {
	if len(p) < 80 || len(p) > 4096 || p[0] != 'd' || p[len(p)-1] != 'e' {
		return false
	}
	var args, method []byte
	var transaction, query bool
	ok := dictionary(p, func(key, value []byte) bool {
		switch string(key) {
		case "a":
			if args != nil || value[0] != 'd' {
				return false
			}
			args = value
		case "q":
			if method != nil {
				return false
			}
			method, _ = bstring(value)
			return string(method) == "get_peers" || string(method) == "announce_peer"
		case "t":
			id, _ := bstring(value)
			if transaction || len(id) == 0 {
				return false
			}
			transaction = true
		case "y":
			if query || string(value) != "1:q" {
				return false
			}
			query = true
		case "r", "e":
			return false
		}
		return true
	})
	return ok && query && transaction && method != nil && peerArguments(args, string(method) == "announce_peer")
}

func peerArguments(args []byte, announce bool) bool {
	var id, hash, token bool
	var port, implied []byte
	ok := dictionary(args, func(key, value []byte) bool {
		switch string(key) {
		case "id", "info_hash":
			field := &id
			if string(key) == "info_hash" {
				field = &hash
			}
			v, _ := bstring(value)
			if *field || len(v) != 20 {
				return false
			}
			*field = true
		case "token":
			v, _ := bstring(value)
			if token || len(v) == 0 {
				return false
			}
			token = true
		case "port":
			if port != nil || value[0] != 'i' {
				return false
			}
			port = value
		case "implied_port":
			if implied != nil || (string(value) != "i0e" && string(value) != "i1e") {
				return false
			}
			implied = value
		}
		return true
	})
	if !ok || !id || !hash || (announce && !token) {
		return false
	}
	// BEP 5 uses the UDP source port when implied_port is set.
	if !announce || string(implied) == "i1e" {
		return true
	}
	if port == nil {
		return false
	}
	n, err := strconv.ParseUint(string(port[1:len(port)-1]), 10, 16)
	return err == nil && n != 0
}

// Walk bencoded dictionaries without copying keys or allocating a tree.
// Unknown extension fields are skipped with a fixed recursion bound.
func dictionary(p []byte, visit func(key, value []byte) bool) bool {
	if len(p) < 2 || p[0] != 'd' || p[len(p)-1] != 'e' {
		return false
	}
	for rest := p[1 : len(p)-1]; len(rest) != 0; {
		key, next := bstring(rest)
		if key == nil {
			return false
		}
		tail := skipBencode(next, 0)
		if tail == nil || !visit(key, next[:len(next)-len(tail)]) {
			return false
		}
		rest = tail
	}
	return true
}

func bstring(b []byte) (value, rest []byte) {
	n := 0
	for i, c := range b {
		if c == ':' && i > 0 && n <= len(b)-i-1 {
			return b[i+1 : i+1+n], b[i+1+n:]
		}
		if i >= 4 || c < '0' || c > '9' || (i > 0 && b[0] == '0') {
			break
		}
		n = n*10 + int(c-'0')
	}
	return nil, nil
}

func skipBencode(b []byte, depth int) []byte {
	if len(b) == 0 || depth > 8 {
		return nil
	}
	switch b[0] {
	case 'd', 'l':
		rest := b[1:]
		for len(rest) > 0 {
			if rest[0] == 'e' {
				return rest[1:]
			}
			if b[0] == 'd' {
				_, rest = bstring(rest)
			}
			rest = skipBencode(rest, depth+1)
		}
		return nil
	case 'i':
		end := bytes.IndexByte(b, 'e')
		if end < 2 {
			return nil
		}
		digits := b[1:end]
		if digits[0] == '-' {
			digits = digits[1:]
		}
		if len(digits) == 0 || (digits[0] == '0' && end != 2) {
			return nil
		}
		for _, c := range digits {
			if c < '0' || c > '9' {
				return nil
			}
		}
		return b[end+1:]
	default:
		_, rest := bstring(b)
		return rest
	}
}
