package main

import (
	"encoding/json"
	"fmt"
	"math"
	"math/bits"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

// hist is a log-linear latency histogram in microseconds (HdrHistogram's layout with 7
// significant bits: every value is kept to within 0.8%). It is not safe for concurrent use;
// give each goroutine its own and merge them, or use lockedHist.
type hist struct {
	counts []uint64
	n      uint64
	sum    float64
	min    uint64
	max    uint64
}

const histSub = 128

func newHist() *hist { return &hist{counts: make([]uint64, histSub+64*64), min: math.MaxUint64} }

func histIndex(v uint64) int {
	if v < histSub {
		return int(v)
	}
	e := bits.Len64(v) - 7
	return histSub + (e-1)*64 + int(v>>e) - 64
}

func histValue(i int) float64 {
	if i < histSub {
		return float64(i)
	}
	e := (i-histSub)/64 + 1
	m := uint64((i-histSub)%64 + 64)
	return float64(m<<e) + float64(uint64(1)<<e)/2
}

func (h *hist) add(d time.Duration) {
	if d < 0 {
		d = 0
	}
	v := uint64(d / time.Microsecond)
	h.counts[histIndex(v)]++
	h.n++
	h.sum += float64(v)
	if v < h.min {
		h.min = v
	}
	if v > h.max {
		h.max = v
	}
}

func (h *hist) merge(o *hist) {
	for i, c := range o.counts {
		h.counts[i] += c
	}
	h.n += o.n
	h.sum += o.sum
	if o.min < h.min {
		h.min = o.min
	}
	if o.max > h.max {
		h.max = o.max
	}
}

func (h *hist) quantile(q float64) float64 {
	if h.n == 0 {
		return 0
	}
	target := uint64(math.Ceil(q * float64(h.n)))
	if target == 0 {
		target = 1
	}
	var seen uint64
	for i, c := range h.counts {
		seen += c
		if seen >= target {
			v := histValue(i)
			return math.Min(math.Max(v, float64(h.min)), float64(h.max))
		}
	}
	return float64(h.max)
}

// summary reports milliseconds.
func (h *hist) summary() map[string]any {
	out := map[string]any{"count": h.n}
	if h.n == 0 {
		return out
	}
	ms := func(us float64) float64 { return round3(us / 1000) }
	out["min_ms"] = ms(float64(h.min))
	out["mean_ms"] = ms(h.sum / float64(h.n))
	out["p50_ms"] = ms(h.quantile(0.50))
	out["p90_ms"] = ms(h.quantile(0.90))
	out["p99_ms"] = ms(h.quantile(0.99))
	out["p999_ms"] = ms(h.quantile(0.999))
	out["max_ms"] = ms(float64(h.max))
	return out
}

type lockedHist struct {
	mu sync.Mutex
	h  *hist
}

func newLockedHist() *lockedHist { return &lockedHist{h: newHist()} }

func (l *lockedHist) add(d time.Duration) {
	l.mu.Lock()
	l.h.add(d)
	l.mu.Unlock()
}

func (l *lockedHist) mergeFrom(o *hist) {
	l.mu.Lock()
	l.h.merge(o)
	l.mu.Unlock()
}

func round3(x float64) float64 { return math.Round(x*1000) / 1000 }
func round1(x float64) float64 { return math.Round(x*10) / 10 }

// timeline counts events per second while a measurement runs, to show stability over time.
type timeline struct {
	count  atomic.Int64
	points []int64
	stop   chan struct{}
	done   chan struct{}
}

func newTimeline() *timeline {
	return &timeline{stop: make(chan struct{}), done: make(chan struct{})}
}

// start begins sampling; counts added before it are folded into the first second.
func (t *timeline) start() {
	go func() {
		defer close(t.done)
		tick := time.NewTicker(time.Second)
		defer tick.Stop()
		last := t.count.Load()
		for {
			select {
			case <-t.stop:
				return
			case <-tick.C:
				n := t.count.Load()
				t.points = append(t.points, n-last)
				last = n
			}
		}
	}()
}

func (t *timeline) finish() []int64 {
	close(t.stop)
	<-t.done
	return t.points
}

// ---------- output ----------

var outMu sync.Mutex

// The measured part of a scenario, so the orchestrator can line it up with server CPU and
// memory samples. Scenarios set it with measured(start, end).
var measureStart, measureEnd time.Time

func measured(start, end time.Time) { measureStart, measureEnd = start, end }

func emit(result map[string]any) {
	if _, ok := result["window_start_ns"]; !ok && !measureStart.IsZero() {
		result["window_start_ns"] = measureStart.UnixNano()
		result["window_end_ns"] = measureEnd.UnixNano()
	}
	result["label"] = *flagLabel
	result["scenario"] = *flagScenario
	result["time"] = time.Now().UTC().Format(time.RFC3339)
	b, err := json.Marshal(result)
	if err != nil {
		fmt.Fprintln(os.Stderr, "json:", err)
		return
	}
	outMu.Lock()
	defer outMu.Unlock()
	fmt.Println(string(b))
	if *flagJSON != "" {
		f, err := os.OpenFile(*flagJSON, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
		if err == nil {
			f.Write(append(b, '\n'))
			f.Close()
		}
	}
}

func logf(format string, args ...any) {
	fmt.Fprintf(os.Stderr, "["+*flagLabel+"] "+format+"\n", args...)
}
