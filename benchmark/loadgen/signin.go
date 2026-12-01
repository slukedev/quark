package main

import (
	"fmt"
	"os"
	"sync"
	"sync/atomic"
	"time"
)

// signInResult collects what many concurrent sign-ins measured.
type signInResult struct {
	clients  []*client
	total    *lockedHist
	tcp      *lockedHist
	tls      *lockedHist
	auth     *lockedHist
	bind     *lockedHist
	presence *lockedHist
	failures int64
	firstErr string
	took     time.Duration
	mech     string
	hashMiss int64
}

// signInMany signs in users first..first+n-1, conc at a time. With keep the clients stay
// connected and are returned in order (nil where a sign-in failed).
func signInMany(o *options, first, n, conc int, keep bool) *signInResult {
	r := &signInResult{
		total: newLockedHist(), tcp: newLockedHist(), tls: newLockedHist(), auth: newLockedHist(),
		bind: newLockedHist(), presence: newLockedHist(),
	}
	if keep {
		r.clients = make([]*client, n)
	}
	var errOnce sync.Once
	var mechOnce sync.Once
	sem := make(chan struct{}, conc)
	var wg sync.WaitGroup
	start := time.Now()
	for i := 0; i < n; i++ {
		wg.Add(1)
		sem <- struct{}{}
		go func(i int) {
			defer wg.Done()
			defer func() { <-sem }()
			c, ph, err := connect(o, username(first+i))
			if err != nil {
				atomic.AddInt64(&r.failures, 1)
				errOnce.Do(func() { r.firstErr = err.Error() })
				return
			}
			mechOnce.Do(func() { r.mech = c.mech })
			if ph.ClientHash > 0 {
				atomic.AddInt64(&r.hashMiss, 1)
			}
			r.total.add(ph.Total)
			r.tcp.add(ph.TCP)
			r.tls.add(ph.TLS)
			r.auth.add(ph.Auth)
			r.bind.add(ph.Bind)
			r.presence.add(ph.Presence)
			if keep {
				r.clients[i] = c
			} else {
				c.close()
			}
		}(i)
	}
	wg.Wait()
	r.took = time.Since(start)
	if r.firstErr != "" {
		logf("%d of %d sign-ins failed; first error: %s", r.failures, n, r.firstErr)
	}
	return r
}

// mustSignIn signs everyone in or exits: a measurement with missing clients would be wrong.
func mustSignIn(o *options, first, n, conc int) []*client {
	r := signInMany(o, first, n, conc, true)
	if r.failures > 0 {
		fmt.Fprintf(os.Stderr, "%d of %d clients could not sign in: %s\n", r.failures, n, r.firstErr)
		os.Exit(1)
	}
	return r.clients
}

func closeAll(cs []*client) {
	for _, c := range cs {
		if c != nil {
			c.close()
		}
	}
}
