package tun

import "sync/atomic"

// TUN knows when a write is actually delivered, including partial UDP batches.
func (w *TCPWriter) SetWayrillDownload(counter *atomic.Uint64) bool {
	w.download.Attach(counter)
	return true
}

func (c *udpConn) SetWayrillDownload(counter *atomic.Uint64) bool {
	if c.wayrill == nil {
		return false
	}
	c.wayrill.download.Attach(counter)
	return true
}
