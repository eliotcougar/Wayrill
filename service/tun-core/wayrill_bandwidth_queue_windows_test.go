//go:build windows

package tun

import "testing"

func TestWayrillBandwidthByBytesAcrossAdaptersAndFlows(t *testing.T) {
	var q fairQueue
	type stream struct {
		level               priorityLevel
		source, size, bytes int
		clock               uint64
	}
	var streams [3][2][]*stream
	byClock := map[*uint64]*stream{}
	add := func(s *stream) { q.push(s.level, s.source, &demand{flow: &s.clock, size: s.size}) }
	for level := background; level <= high; level++ {
		for source := range 2 {
			for i := 0; i < 1+7*source; i++ {
				s := &stream{level: level, source: source, size: 300 + 97*i + int(level)*53}
				streams[level][source] = append(streams[level][source], s)
				byClock[&s.clock] = s
				add(s)
			}
		}
	}
	for range 50000 {
		r := q.next()
		s := byClock[r.flow]
		s.bytes += r.size
		add(s)
	}
	unit := streams[background][0][0].bytes
	for _, s := range byClock {
		want := (unit << s.level) / len(streams[s.level][s.source])
		if d := s.bytes - want; d < -4000 || d > 4000 {
			t.Fatalf("%+v: want about %d", s, want)
		}
	}
}
