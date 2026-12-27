//go:build windows

package tun

import "github.com/xtls/xray-core/common/buf"

// Most sockets keep their original FIFO. Split only when a second destination
// shares the socket and has a different priority. The queue mutex, notification
// channel, packet limit and byte budget remain common to all lanes.
type udpLanes struct {
	flow    *bandwidthFlow
	packets [3][]*buf.Buffer
	aging   [3]udpBacklog
	next    int
}

func (q *packetQueue) isolateAlias(flow *bandwidthFlow, port uint16) {
	if flow == nil || flow.class(port) == flow.level {
		return
	}
	q.mu.Lock()
	defer q.mu.Unlock()
	if q.lanes == nil && !q.closed {
		q.lanes = &udpLanes{flow: flow}
		q.lanes.packets[flow.level] = q.items
		q.items = nil
	}
}

// All operations below run under q.mu. A destination has a fixed class for
// the lifetime of its verified route, so each destination stays in order.
func (q *packetQueue) queued() int {
	if l := q.lanes; l != nil {
		return len(l.packets[background]) + len(l.packets[normal]) + len(l.packets[high])
	}
	return len(q.items)
}

func (q *packetQueue) enqueue(b *buf.Buffer) bool {
	items := &q.items
	var level priorityLevel
	if l := q.lanes; l != nil {
		level = l.flow.level
		if b.UDP != nil {
			level = l.flow.class(uint16(b.UDP.Port))
		}
		items = &l.packets[level]
	}
	if q.queued() >= q.limit || !q.reserve(queuedUDPBytes(b)) {
		if q.pressure != nil {
			count(q.pressure.udpOverflow, 1)
		}
		if q.lanes == nil || !q.replaceLower(level, b) {
			return false
		}
	}
	*items = append(*items, b)
	return true
}

func (q *packetQueue) reserve(size int64) bool {
	if q.budget != nil {
		if q.budget.Add(size) > wayrillUDPQueuedByteLimit {
			q.budget.Add(-size)
			return false
		}
		if q.pressure != nil {
			count(q.pressure.udpBytes, size)
		}
	}
	return true
}

// At capacity, exchange a lower-priority tail for the new datagram. Leave
// each lane a chance to progress and preserve the remaining FIFO order.
func (q *packetQueue) replaceLower(level priorityLevel, b *buf.Buffer) bool {
	for lower := background; lower < level; lower++ {
		packets := q.lanes.packets[lower]
		last := len(packets) - 1
		if last < 1 || !q.reserve(queuedUDPBytes(b)-queuedUDPBytes(packets[last])) {
			continue
		}
		packets[last].Release()
		packets[last] = nil
		q.lanes.packets[lower] = packets[:last]
		age := &q.lanes.aging[lower]
		age.marked = min(age.marked, last)
		return true
	}
	return false
}

func (q *packetQueue) dequeue() *buf.Buffer {
	items := &q.items
	if l := q.lanes; l != nil {
		for range serviceOrder {
			level := serviceOrder[l.next]
			l.next = (l.next + 1) % len(serviceOrder)
			if len(l.packets[level]) > 0 {
				items = &l.packets[level]
				break
			}
		}
	}
	b := (*items)[0]
	(*items)[0] = nil
	*items = (*items)[1:]
	if len(*items) == 0 {
		*items = nil
	}
	q.releaseBudget(b)
	return b
}
