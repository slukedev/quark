package main

import (
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// An open-loop rate sweep: senders emit stanzas on a fixed schedule whatever the server does,
// and latency is measured from when each stanza was due, not when it was written. A server
// that falls behind can't hide it by slowing the senders down (no coordinated omission).
// Each step's offered rate is held for -warmup plus -step; the sweep stops at the first step
// that loses stanzas, misses the p99 target, or that the senders could not keep up with.

type sender struct {
	c      *client
	share  float64               // fraction of the total offered rate
	stanza func(p string) string // wraps a payload in the stanza to send
}

type sweep struct {
	name      string
	senders   []*sender
	receivers []*client
	fanout    int                                      // deliveries expected per stanza sent
	extract   func(c *client, b []byte) (string, bool) // payload of a counted stanza
	unit      string                                   // what one delivery is, for the output
}

const maxSteps = 64

type recvState struct {
	mu    sync.Mutex
	hists [maxSteps]*hist
}

func (s *sweep) run(rates []float64) {
	var winStart, winEnd [maxSteps]atomic.Int64
	var sent, recv [maxSteps]atomic.Int64
	states := make([]*recvState, len(s.receivers))
	pad := strings.Repeat("x", max(0, *flagBody-30))

	for i, c := range s.receivers {
		st := &recvState{}
		states[i] = st
		go func() {
			for {
				b, err := c.recv()
				if err != nil {
					return
				}
				now := time.Now().UnixNano()
				p, ok := s.extract(c, b)
				if !ok || len(p) < 3 || p[0] != 's' {
					continue
				}
				a, rest, _ := strings.Cut(p[1:], "|")
				ts, _, _ := strings.Cut(rest, "|")
				step, err1 := strconv.Atoi(a)
				due, err2 := strconv.ParseInt(ts, 10, 64)
				if err1 != nil || err2 != nil || step < 0 || step >= maxSteps {
					continue
				}
				if due < winStart[step].Load() || due >= winEnd[step].Load() {
					continue
				}
				recv[step].Add(1)
				st.mu.Lock()
				if st.hists[step] == nil {
					st.hists[step] = newHist()
				}
				st.hists[step].add(time.Duration(now - due))
				st.mu.Unlock()
			}
		}()
	}

	best := 0.0
	for step, rate := range rates {
		if step >= maxSteps {
			break
		}
		begin := time.Now().Add(200 * time.Millisecond)
		ws := begin.Add(*flagWarmup)
		we := ws.Add(*flagStep)
		winStart[step].Store(ws.UnixNano())
		winEnd[step].Store(we.UnixNano())
		var wg sync.WaitGroup
		// How late the senders got against their schedule. A late sender means the load generator
		// (or a server pushing back on writes) didn't let it send the offered rate.
		var late atomic.Int64
		for _, sd := range s.senders {
			r := rate * sd.share
			if r <= 0 {
				continue
			}
			interval := time.Duration(float64(time.Second) / r)
			wg.Add(1)
			go func() {
				defer wg.Done()
				// Spread the senders' phases so they don't all fire on the same tick.
				t := begin.Add(time.Duration(fastRand(uint64(interval))))
				prefix := "s" + strconv.Itoa(step) + "|"
				for t.Before(we) {
					if d := time.Until(t); d > 0 {
						if sd.c.flush() != nil {
							return
						}
						time.Sleep(d)
					}
					due := t.UnixNano()
					sd.c.sendNoFlush(sd.stanza(prefix + strconv.FormatInt(due, 10) + "|" + pad))
					if !t.Before(ws) {
						sent[step].Add(1)
						if l := time.Now().UnixNano() - due; l > late.Load() {
							late.Store(l) // racy max, good enough for a threshold
						}
					}
					t = t.Add(interval)
				}
				sd.c.flush()
			}()
		}
		wg.Wait()
		sendSecs := we.Sub(ws).Seconds()
		want := sent[step].Load() * int64(s.fanout)
		// Drain: wait for stragglers, up to 5 s past the latency target.
		deadline := time.Now().Add(5*time.Second + time.Duration(*flagSLO)*time.Millisecond)
		for recv[step].Load() < want && time.Now().Before(deadline) {
			time.Sleep(20 * time.Millisecond)
		}
		h := newHist()
		for _, st := range states {
			st.mu.Lock()
			if st.hists[step] != nil {
				h.merge(st.hists[step])
			}
			st.mu.Unlock()
		}
		got := recv[step].Load()
		lost, extra := want-got, int64(0)
		if lost < 0 {
			lost, extra = 0, -lost
		}
		sum := h.summary()
		p99, _ := sum["p99_ms"].(float64)
		sentRate := float64(sent[step].Load()) / sendSecs
		lateMs := float64(late.Load()) / 1e6
		keptUp := lateMs <= *flagSLO
		pass := lost == 0 && got > 0 && p99 <= *flagSLO && keptUp
		emit(map[string]any{
			"kind": "step", "step": step, "offered_per_s": rate, "sent_per_s": round1(sentRate),
			"delivered_per_s": round1(float64(got) / sendSecs), "fanout": s.fanout, "unit": s.unit,
			"sent": sent[step].Load(), "delivered": got, "lost": lost, "extra": extra, "senders_late_ms": round3(lateMs),
			"latency": sum, "slo_p99_ms": *flagSLO, "pass": pass,
			"window_start_ns": ws.UnixNano(), "window_end_ns": we.UnixNano(),
		})
		logf("%s step %d: offered %.0f/s, delivered %.0f %s/s, p99 %.2f ms, lost %d, extra %d, pass=%v",
			s.name, step, rate, float64(got)/sendSecs, s.unit, p99, lost, extra, pass)
		if !pass {
			break
		}
		best = rate
		time.Sleep(2 * time.Second)
	}
	emit(map[string]any{"kind": "summary", "max_rate_per_s": best, "fanout": s.fanout, "unit": s.unit,
		"max_deliveries_per_s": best * float64(s.fanout), "slo_p99_ms": *flagSLO})
}

var randState atomic.Uint64

func fastRand(n uint64) uint64 {
	if n == 0 {
		return 0
	}
	x := randState.Add(0x9E3779B97F4A7C15)
	x ^= x >> 31
	x *= 0xBF58476D1CE4E5B9
	x ^= x >> 29
	return x % n
}
