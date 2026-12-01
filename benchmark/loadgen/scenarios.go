package main

import (
	"fmt"
	"math"
	"os"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"time"
)

// ---------- login ----------

// runLogin: -users full sign-ins, -concurrency at a time. A first, untimed pass warms the
// server and fills the client's SCRAM key cache, as a returning chat app would have it.
func runLogin() {
	o := baseOptions()
	warm := signInMany(o, *flagFirst, *flagUsers, *flagConc, false)
	if warm.failures == int64(*flagUsers) {
		fmt.Fprintln(os.Stderr, "every sign-in failed:", warm.firstErr)
		os.Exit(1)
	}
	time.Sleep(2 * time.Second)
	t0 := time.Now()
	r := signInMany(o, *flagFirst, *flagUsers, *flagConc, false)
	measured(t0, time.Now())
	ok := float64(*flagUsers) - float64(r.failures)
	emit(map[string]any{
		"users": *flagUsers, "concurrency": *flagConc, "mech": r.mech, "failures": r.failures,
		"first_error": r.firstErr, "seconds": round3(r.took.Seconds()),
		"logins_per_s": round1(ok / r.took.Seconds()), "client_hash_misses": r.hashMiss,
		"latency": r.total.h.summary(),
		"phases": map[string]any{
			"tcp": r.tcp.h.summary(), "tls": r.tls.h.summary(), "auth": r.auth.h.summary(),
			"bind": r.bind.h.summary(), "presence": r.presence.h.summary(),
		},
	})
}

// ---------- pingpong ----------

// runPingPong: -pairs pairs; A keeps -window messages in flight to B, B echoes each one back.
// Closed loop: measures round-trip latency (window 1) and saturated throughput (bigger windows).
func runPingPong() {
	o := baseOptions()
	cs := mustSignIn(o, *flagFirst, 2**flagPairs, *flagConc)
	body := strings.Repeat("x", max(0, *flagBody-20))
	var measuring atomic.Bool
	var errs atomic.Int64
	tl := newTimeline()
	hists := make([]*hist, *flagPairs)
	stopAt := time.Now().Add(*flagWarmup + *flagDuration)
	var wg sync.WaitGroup
	for p := 0; p < *flagPairs; p++ {
		a, b := cs[2*p], cs[2*p+1]
		aj, bj := bareJID(*flagFirst+2*p), bareJID(*flagFirst+2*p+1)
		hists[p] = newHist()
		h := hists[p]
		go func() { // B echoes
			for {
				m, err := b.recv()
				if err != nil {
					return
				}
				if elName(m) != "message" {
					continue
				}
				if bd, ok := childText(m, "body"); ok {
					b.send("<message to='" + aj + "' type='chat'><body>" + bd + "</body></message>")
				}
			}
		}()
		wg.Add(1)
		go func() {
			defer wg.Done()
			send := func() error {
				return a.send("<message to='" + bj + "' type='chat'><body>" +
					strconv.FormatInt(time.Now().UnixNano(), 10) + "|" + body + "</body></message>")
			}
			for i := 0; i < *flagWindow; i++ {
				send()
			}
			a.raw.SetReadDeadline(stopAt.Add(*flagTimeout))
			for time.Now().Before(stopAt) {
				m, err := a.recv()
				if err != nil {
					errs.Add(1)
					return
				}
				if elName(m) != "message" {
					continue
				}
				bd, ok := childText(m, "body")
				if !ok {
					continue
				}
				ts, _, _ := strings.Cut(bd, "|")
				ns, err := strconv.ParseInt(ts, 10, 64)
				if err != nil {
					continue
				}
				if measuring.Load() {
					h.add(time.Duration(time.Now().UnixNano() - ns))
					tl.count.Add(2) // A -> B and B -> A
				}
				send()
			}
		}()
	}
	time.Sleep(*flagWarmup)
	start := tl.count.Load()
	tl.start()
	measuring.Store(true)
	mStart := time.Now()
	wg.Wait()
	secs := time.Since(mStart).Seconds()
	measured(mStart, time.Now())
	measuring.Store(false)
	points := tl.finish()
	closeAll(cs)
	all := newHist()
	for _, h := range hists {
		all.merge(h)
	}
	delivered := tl.count.Load() - start
	emit(map[string]any{
		"pairs": *flagPairs, "window": *flagWindow, "body_bytes": *flagBody, "seconds": round3(secs),
		"messages_delivered": delivered, "messages_per_s": round1(float64(delivered) / secs),
		"round_trip": all.summary(), "pair_errors": errs.Load(), "timeline_per_s": points,
	})
}

// ---------- rate ----------

// runRate: -pairs pairs, A sends to B on a fixed schedule; one-way delivery latency.
func runRate() {
	o := baseOptions()
	cs := mustSignIn(o, *flagFirst, 2**flagPairs, *flagConc)
	s := &sweep{name: "rate", fanout: 1, unit: "messages",
		extract: func(c *client, b []byte) (string, bool) {
			if elName(b) != "message" {
				return "", false
			}
			return childText(b, "body")
		}}
	for p := 0; p < *flagPairs; p++ {
		to := bareJID(*flagFirst + 2*p + 1)
		s.senders = append(s.senders, &sender{c: cs[2*p], share: 1 / float64(*flagPairs),
			stanza: func(pl string) string {
				return "<message to='" + to + "' type='chat'><body>" + pl + "</body></message>"
			}})
		s.receivers = append(s.receivers, cs[2*p+1])
	}
	s.run(parseRates())
	closeAll(cs)
}

// ---------- muc ----------

// runMUC: -rooms rooms of -members each; every member posts on a fixed schedule and every
// post is delivered to every member (fan-out = members).
func runMUC() {
	if *flagMUCDomain == "" {
		fmt.Fprintln(os.Stderr, "-muc-domain is required")
		os.Exit(2)
	}
	o := baseOptions()
	n := *flagRooms * *flagMembers
	cs := mustSignIn(o, *flagFirst, n, *flagConc)
	rooms := make([]string, *flagRooms)
	var wg sync.WaitGroup
	var joinErr atomic.Value
	for r := 0; r < *flagRooms; r++ {
		rooms[r] = fmt.Sprintf("benchroom%d@%s", r+1, *flagMUCDomain)
		members := cs[r**flagMembers : (r+1)**flagMembers]
		wg.Add(1)
		go func(room string) {
			defer wg.Done()
			// The first member creates the room (and unlocks it if the server locks new
			// rooms), then the others join together.
			if err := joinRoom(members[0], room, "m0"); err != nil {
				joinErr.CompareAndSwap(nil, err)
				return
			}
			var jw sync.WaitGroup
			for i, c := range members[1:] {
				jw.Add(1)
				go func() {
					defer jw.Done()
					if err := joinRoom(c, room, "m"+strconv.Itoa(i+1)); err != nil {
						joinErr.CompareAndSwap(nil, err)
					}
				}()
			}
			jw.Wait()
		}(rooms[r])
	}
	wg.Wait()
	if e := joinErr.Load(); e != nil {
		fmt.Fprintln(os.Stderr, "joining rooms:", e)
		os.Exit(1)
	}
	// Joining sends a burst of presence to every room; let the server work through it before
	// measuring. A ping answered on every connection means its backlog is gone.
	t := time.Now()
	settle(cs)
	logf("%d people joined %d rooms; server settled in %.1fs", n, *flagRooms, time.Since(t).Seconds())
	time.Sleep(2 * time.Second)
	s := &sweep{name: "muc", fanout: *flagMembers, unit: "deliveries",
		extract: func(c *client, b []byte) (string, bool) {
			if elName(b) != "message" || elAttr(b, "type") != "groupchat" {
				return "", false
			}
			return childText(b, "body")
		}}
	for i, c := range cs {
		room := rooms[i / *flagMembers]
		s.senders = append(s.senders, &sender{c: c, share: 1 / float64(n),
			stanza: func(pl string) string {
				return "<message to='" + room + "' type='groupchat'><body>" + pl + "</body></message>"
			}})
		s.receivers = append(s.receivers, c)
	}
	s.run(parseRates())
	closeAll(cs)
}

// settle pings the server from every client and waits for all the answers.
func settle(cs []*client) {
	var wg sync.WaitGroup
	for _, c := range cs {
		wg.Add(1)
		go func() {
			defer wg.Done()
			c.raw.SetReadDeadline(time.Now().Add(2 * time.Minute))
			c.iq("settle", "<iq type='get' id='settle' to='"+*flagDomain+"'><ping xmlns='urn:xmpp:ping'/></iq>")
			c.raw.SetReadDeadline(time.Time{})
		}()
	}
	wg.Wait()
}

func joinRoom(c *client, room, nick string) error {
	c.raw.SetReadDeadline(time.Now().Add(*flagTimeout))
	defer c.raw.SetReadDeadline(time.Time{})
	c.send("<presence to='" + room + "/" + nick + "'><x xmlns='http://jabber.org/protocol/muc'><history maxstanzas='0'/></x></presence>")
	for {
		b, err := c.recv()
		if err != nil {
			return fmt.Errorf("%s: %w", room, err)
		}
		if elName(b) != "presence" || !strings.HasPrefix(elAttr(b, "from"), room+"/") {
			continue
		}
		if elAttr(b, "type") == "error" {
			return fmt.Errorf("%s: %.300s", room, b)
		}
		if !has(b, "code='110'") && !has(b, `code="110"`) {
			continue
		}
		if has(b, "code='201'") || has(b, `code="201"`) {
			// New room, locked until configured: accept the default configuration.
			r, err := c.iq("cfg", "<iq type='set' id='cfg' to='"+room+"'><query xmlns='http://jabber.org/protocol/muc#owner'><x xmlns='jabber:x:data' type='submit'/></query></iq>")
			if err != nil {
				return err
			}
			if elAttr(r, "type") != "result" {
				return fmt.Errorf("configuring %s: %.300s", room, r)
			}
		}
		return nil
	}
}

// ---------- presence ----------

// Users first..first+users-1 form groups of contacts+1 people who all have each other as
// contacts. presence-setup creates those subscriptions (idempotent); presence measures how
// fast a presence change reaches every contact.

func groupOf(i int) (lo, hi int) { // indexes into the user range
	g := *flagContacts + 1
	lo = i / g * g
	return lo, min(lo+g, *flagUsers)
}

func runPresenceSetup() {
	o := baseOptions()
	o.presence = false
	cs := mustSignIn(o, *flagFirst, *flagUsers, *flagConc)
	// Approve every subscription request.
	for _, c := range cs {
		c := c
		go func() {
			for {
				b, err := c.recv()
				if err != nil {
					return
				}
				if elName(b) == "presence" && elAttr(b, "type") == "subscribe" {
					c.send("<presence to='" + strings.SplitN(elAttr(b, "from"), "/", 2)[0] + "' type='subscribed'/>")
				}
				if elName(b) == "iq" && elAttr(b, "id") == "ro" {
					if ch, ok := rosterWait.LoadAndDelete(c); ok {
						ch.(chan int) <- strings.Count(string(b), "subscription='both'") + strings.Count(string(b), `subscription="both"`)
					}
				}
			}
		}()
	}
	for _, c := range cs {
		c.send("<presence/>")
	}
	time.Sleep(time.Second)
	// Requests go one direction at a time (lower number first, then higher), never crossing:
	// two people asking each other at the same moment is a different test, and a race some
	// servers lose. Anything still incomplete is asked again.
	missing := -1
	for attempt := 0; attempt < 4 && missing != 0; attempt++ {
		for _, upward := range []bool{true, false} {
			for i, c := range cs {
				lo, hi := groupOf(i)
				for j := lo; j < hi; j++ {
					if j != i && (j > i) == upward {
						c.sendNoFlush("<presence to='" + bareJID(*flagFirst+j) + "' type='subscribe'/>")
					}
				}
				c.flush()
			}
			time.Sleep(time.Duration(3+*flagUsers**flagContacts/4000) * time.Second)
		}
		missing = 0
		for i := range cs {
			lo, hi := groupOf(i)
			missing += hi - lo - 1 - mutualContacts(cs[i])
		}
		logf("presence setup, attempt %d: %d subscriptions still incomplete", attempt+1, missing)
	}
	if missing != 0 {
		fmt.Fprintf(os.Stderr, "%d subscriptions could not be completed\n", missing)
		os.Exit(1)
	}
	closeAll(cs)
	emit(map[string]any{"users": *flagUsers, "contacts": *flagContacts})
}

// mutualContacts asks the server for c's roster. Its reader goroutine (presence-setup) is
// the only reader, so the roster arrives there: this sends the request and waits for the count.
func mutualContacts(c *client) int {
	ch := make(chan int, 1)
	rosterWait.Store(c, ch)
	c.send("<iq type='get' id='ro'><query xmlns='jabber:iq:roster'/></iq>")
	select {
	case n := <-ch:
		return n
	case <-time.After(*flagTimeout):
		return 0
	}
}

var rosterWait sync.Map // *client -> chan int

func runPresence() {
	o := baseOptions()
	o.presence = false
	cs := mustSignIn(o, *flagFirst, *flagUsers, *flagConc)
	// Check the rosters first: a missing subscription would look like lost presence.
	bad := 0
	for i, c := range cs {
		r, err := c.iq("ro", "<iq type='get' id='ro'><query xmlns='jabber:iq:roster'/></iq>")
		if err != nil {
			fmt.Fprintln(os.Stderr, "roster:", err)
			os.Exit(1)
		}
		lo, hi := groupOf(i)
		if strings.Count(string(r), "subscription='both'")+strings.Count(string(r), `subscription="both"`) < hi-lo-1 {
			if bad == 0 {
				logf("first incomplete roster (%s): %.1500s", c.user, r)
			}
			bad++
		}
	}
	if bad > 0 {
		fmt.Fprintf(os.Stderr, "%d of %d users are missing mutual subscriptions; run presence-setup\n", bad, len(cs))
		os.Exit(1)
	}
	for _, c := range cs {
		c.send("<presence/>")
	}
	time.Sleep(2 * time.Second)
	s := &sweep{name: "presence", fanout: *flagContacts, unit: "deliveries",
		extract: func(c *client, b []byte) (string, bool) {
			if elName(b) != "presence" || elAttr(b, "type") != "" {
				return "", false
			}
			from := elAttr(b, "from")
			if strings.HasPrefix(from, c.user+"@") { // our own presence echoed back
				return "", false
			}
			return childText(b, "status")
		}}
	if *flagUsers%(*flagContacts+1) != 0 {
		fmt.Fprintln(os.Stderr, "-users must be a multiple of -contacts+1")
		os.Exit(2)
	}
	for _, c := range cs {
		s.senders = append(s.senders, &sender{c: c, share: 1 / float64(len(cs)),
			stanza: func(pl string) string { return "<presence><status>" + pl + "</status></presence>" }})
		s.receivers = append(s.receivers, c)
	}
	s.run(parseRates())
	closeAll(cs)
}

// ---------- mam ----------

// runMAM: -queriers users each with -archive messages in their history (topped up if
// missing) page back through it -page messages at a time, as a client catching up does.
func runMAM() {
	o := baseOptions()
	q := *flagQueriers
	cs := mustSignIn(o, *flagFirst, 2*q, *flagConc)
	readers, writers := cs[:q], cs[q:]
	// Top up each archive to -archive messages.
	var wg sync.WaitGroup
	var filled atomic.Int64
	for i := 0; i < q; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			have, err := archiveCount(readers[i])
			if err != nil {
				fmt.Fprintln(os.Stderr, "mam count:", err)
				os.Exit(1)
			}
			// Prosody doesn't count archives (RSM <count/>). Without a count, only -fill always
			// adds messages, so a measurement never grows an archive it can't see.
			if *flagFill == "never" || (have < 0 && *flagFill != "always") {
				return
			}
			have = max(have, 0)
			to := readers[i].user + "@" + *flagDomain
			for n := have; n < *flagArchive; n++ {
				writers[i].sendNoFlush("<message to='" + to + "' type='chat'><body>archived message " + strconv.Itoa(n) + " " + strings.Repeat("x", 60) + "</body></message>")
				filled.Add(1)
				if n%50 == 49 {
					writers[i].flush()
					writers[i].iq("p", "<iq type='get' id='p'><ping xmlns='urn:xmpp:ping'/></iq>")
				}
			}
			writers[i].flush()
		}(i)
	}
	wg.Wait()
	if filled.Load() > 0 {
		logf("added %d messages to archives; waiting for them to be stored", filled.Load())
		time.Sleep(3 * time.Second)
	}
	have, _ := archiveCount(readers[0])
	// Discard live copies of the fill messages before measuring.
	closeAll(writers)

	var measuring atomic.Bool
	var queries, results, short, errs atomic.Int64
	hists := make([]*hist, q)
	stopAt := time.Now().Add(*flagWarmup + *flagDuration)
	var qw sync.WaitGroup
	for i, c := range readers {
		hists[i] = newHist()
		h := hists[i]
		qw.Add(1)
		go func() {
			defer qw.Done()
			n := 0
			for time.Now().Before(stopAt) {
				n++
				id := "q" + strconv.Itoa(n)
				t := time.Now()
				c.send("<iq type='set' id='" + id + "'><query xmlns='urn:xmpp:mam:2' queryid='" + id + "'><set xmlns='http://jabber.org/protocol/rsm'><max>" + strconv.Itoa(*flagPage) + "</max><before/></set></query></iq>")
				got := 0
				for {
					b, err := c.recv()
					if err != nil {
						errs.Add(1)
						return
					}
					name := elName(b)
					if name == "message" && has(b, "urn:xmpp:mam:2") {
						got++
						continue
					}
					if name == "iq" && elAttr(b, "id") == id {
						if elAttr(b, "type") != "result" {
							errs.Add(1)
						}
						break
					}
				}
				if measuring.Load() {
					h.add(time.Since(t))
					queries.Add(1)
					results.Add(int64(got))
					if got < min(*flagPage, *flagArchive) {
						short.Add(1)
					}
				}
			}
		}()
	}
	time.Sleep(*flagWarmup)
	measuring.Store(true)
	mStart := time.Now()
	qw.Wait()
	secs := time.Since(mStart).Seconds()
	measured(mStart, time.Now())
	closeAll(readers)
	all := newHist()
	for _, h := range hists {
		all.merge(h)
	}
	emit(map[string]any{
		"queriers": q, "archive": *flagArchive, "archive_seen": have, "page": *flagPage,
		"queries_per_s": round1(float64(queries.Load()) / secs), "messages_per_s": round1(float64(results.Load()) / secs),
		"query_latency": all.summary(), "short_pages": short.Load(), "errors": errs.Load(), "seconds": round3(secs),
	})
}

func archiveCount(c *client) (int, error) {
	r, err := c.iq("cnt", "<iq type='set' id='cnt'><query xmlns='urn:xmpp:mam:2' queryid='cnt'><set xmlns='http://jabber.org/protocol/rsm'><max>0</max></set></query></iq>")
	if err != nil {
		return 0, err
	}
	if elAttr(r, "type") != "result" {
		return 0, fmt.Errorf("%.300s", r)
	}
	s, ok := childText(r, "count")
	if !ok {
		return -1, nil // the server doesn't say
	}
	return strconv.Atoi(strings.TrimSpace(s))
}

// ---------- offline ----------

// runOffline: -offline messages wait for each of -queriers signed-out users; then all of them
// sign in at once. Measures how long until every waiting message has arrived.
func runOffline() {
	o := baseOptions()
	q := *flagQueriers
	senders := mustSignIn(o, *flagFirst+q, q, *flagConc)
	var got [1 << 12]atomic.Int64
	ro := baseOptions()
	ro.tap = func(c *client, b []byte) {
		if elName(b) == "message" && has(b, "offline-bench") {
			n, _ := strconv.Atoi(strings.TrimPrefix(c.user, *flagPrefix))
			got[(n-*flagFirst)%len(got)].Add(1)
		}
	}
	all := newHist()
	storeH := newHist()
	var missing int64
	t0 := time.Now()
	for round := 0; round < *flagRounds; round++ {
		for i := range q {
			got[i].Store(0)
		}
		// Store phase: every sender fills its partner's offline queue, then pings so we know
		// the server has taken them all.
		t0 := time.Now()
		var wg sync.WaitGroup
		for i, s := range senders {
			wg.Add(1)
			go func() {
				defer wg.Done()
				to := bareJID(*flagFirst + i)
				t := time.Now()
				for k := 0; k < *flagOffline; k++ {
					s.sendNoFlush("<message to='" + to + "' type='chat'><body>offline-bench " + strconv.Itoa(k) + " " + strings.Repeat("x", 60) + "</body></message>")
				}
				s.flush()
				s.iq("p", "<iq type='get' id='p'><ping xmlns='urn:xmpp:ping'/></iq>")
				storeH.add(time.Since(t))
			}()
		}
		wg.Wait()
		storeSecs := time.Since(t0).Seconds()
		time.Sleep(time.Second)
		// Delivery phase.
		var dw sync.WaitGroup
		var rcs []*client
		var rmu sync.Mutex
		for i := 0; i < q; i++ {
			dw.Add(1)
			go func(i int) {
				defer dw.Done()
				t := time.Now()
				c, _, err := connect(ro, username(*flagFirst+i))
				if err != nil {
					logf("offline sign-in: %v", err)
					return
				}
				rmu.Lock()
				rcs = append(rcs, c)
				rmu.Unlock()
				deadline := time.Now().Add(*flagTimeout)
				c.raw.SetReadDeadline(deadline)
				for got[i].Load() < int64(*flagOffline) {
					if _, err := c.recv(); err != nil {
						break
					}
				}
				if got[i].Load() >= int64(*flagOffline) {
					all.add(time.Since(t))
				}
			}(i)
		}
		dw.Wait()
		for i := 0; i < q; i++ {
			if d := int64(*flagOffline) - got[i].Load(); d > 0 {
				missing += d
			}
		}
		closeAll(rcs)
		logf("offline round %d: stored %d messages in %.2fs", round, q**flagOffline, storeSecs)
		time.Sleep(2 * time.Second)
	}
	measured(t0, time.Now())
	closeAll(senders)
	emit(map[string]any{
		"receivers": q, "waiting": *flagOffline, "rounds": *flagRounds,
		"sign_in_to_all_delivered": all.summary(), "store": storeH.summary(), "missing": missing,
	})
}

// ---------- iq ----------

// runIQ: -users clients each keep -window XEP-0199 pings to the server in flight. The cheapest
// request a server answers itself, so it shows per-stanza overhead without routing.
func runIQ() {
	o := baseOptions()
	cs := mustSignIn(o, *flagFirst, *flagUsers, *flagConc)
	var measuring atomic.Bool
	var count, errs atomic.Int64
	hists := make([]*hist, len(cs))
	stopAt := time.Now().Add(*flagWarmup + *flagDuration)
	var wg sync.WaitGroup
	for i, c := range cs {
		hists[i] = newHist()
		h := hists[i]
		wg.Add(1)
		go func() {
			defer wg.Done()
			send := func() {
				c.send("<iq type='get' id='" + strconv.FormatInt(time.Now().UnixNano(), 10) + "' to='" + *flagDomain + "'><ping xmlns='urn:xmpp:ping'/></iq>")
			}
			for k := 0; k < *flagWindow; k++ {
				send()
			}
			c.raw.SetReadDeadline(stopAt.Add(*flagTimeout))
			for time.Now().Before(stopAt) {
				b, err := c.recv()
				if err != nil {
					errs.Add(1)
					return
				}
				if elName(b) != "iq" {
					continue
				}
				ns, err := strconv.ParseInt(elAttr(b, "id"), 10, 64)
				if err != nil {
					continue
				}
				if elAttr(b, "type") != "result" {
					errs.Add(1)
				}
				if measuring.Load() {
					h.add(time.Duration(time.Now().UnixNano() - ns))
					count.Add(1)
				}
				send()
			}
		}()
	}
	time.Sleep(*flagWarmup)
	measuring.Store(true)
	mStart := time.Now()
	wg.Wait()
	secs := time.Since(mStart).Seconds()
	measured(mStart, time.Now())
	closeAll(cs)
	all := newHist()
	for _, h := range hists {
		all.merge(h)
	}
	emit(map[string]any{"clients": len(cs), "window": *flagWindow, "iq_per_s": round1(float64(count.Load()) / secs),
		"round_trip": all.summary(), "errors": errs.Load(), "seconds": round3(secs)})
}

// ---------- resume ----------

// runResume: -users phones with stream management lose their connection and come back with
// XEP-0198 resumption, -rounds times. Compared with a full sign-in measured the same way.
func runResume() {
	o := baseOptions()
	o.sm = true
	r := signInMany(o, *flagFirst, *flagUsers, *flagConc, true)
	if r.failures > 0 {
		fmt.Fprintln(os.Stderr, "sign-in with stream management failed:", r.firstErr)
		os.Exit(1)
	}
	cs := r.clients
	resumeH := newLockedHist()
	var fails atomic.Int64
	var firstErr atomic.Value
	t0 := time.Now()
	for round := 0; round < *flagRounds; round++ {
		sem := make(chan struct{}, *flagConc)
		var wg sync.WaitGroup
		for i := range cs {
			wg.Add(1)
			sem <- struct{}{}
			go func() {
				defer wg.Done()
				defer func() { <-sem }()
				old := cs[i]
				old.drop()
				c, ph, err := resume(o, old)
				if err != nil {
					fails.Add(1)
					firstErr.CompareAndSwap(nil, err.Error())
					// Fall back to a fresh session so later rounds still run.
					c, _, err = connect(o, old.user)
					if err != nil {
						return
					}
					c.enableSM()
				} else {
					resumeH.add(ph.Total)
				}
				cs[i] = c
			}()
		}
		wg.Wait()
		time.Sleep(time.Second)
	}
	measured(t0, time.Now())
	closeAll(cs)
	fe, _ := firstErr.Load().(string)
	emit(map[string]any{"users": *flagUsers, "rounds": *flagRounds, "resume": resumeH.h.summary(),
		"full_sign_in": r.total.h.summary(), "failures": fails.Load(), "first_error": fe})
}

// ---------- idle ----------

// runIdle: -users clients sign in and stay connected for -duration (the orchestrator reads
// the server's memory meanwhile).
func runIdle() {
	o := baseOptions()
	r := signInMany(o, *flagFirst, *flagUsers, *flagConc, true)
	logf("%d connected (%d failed) in %.1fs; holding for %s", *flagUsers-int(r.failures), r.failures, r.took.Seconds(), *flagDuration)
	for _, c := range r.clients {
		if c != nil {
			go func() {
				for {
					if _, err := c.recv(); err != nil {
						return
					}
				}
			}()
		}
	}
	fmt.Fprintln(os.Stderr, "IDLE-READY")
	holdStart := time.Now()
	stop := time.After(*flagDuration)
	tick := time.NewTicker(30 * time.Second)
	for done := false; !done; {
		select {
		case <-stop:
			done = true
		case <-tick.C:
			for _, c := range r.clients {
				if c != nil {
					c.send(" ")
				}
			}
		}
	}
	measured(holdStart, time.Now())
	closeAll(r.clients)
	emit(map[string]any{"users": *flagUsers, "failures": r.failures, "first_error": r.firstErr,
		"connect_seconds": round3(r.took.Seconds()), "sign_in": r.total.h.summary()})
}

// ---------- mixed ----------

// runMixed: a community server on an ordinary day. -users people online send chat messages to
// random other people (Poisson arrivals, -rate per second in total) and their apps ping the
// server (-iq-rate). The orchestrator reports the CPU this costs each server.
func runMixed() {
	o := baseOptions()
	cs := mustSignIn(o, *flagFirst, *flagUsers, *flagConc)
	pad := strings.Repeat("x", max(0, *flagBody-20))
	var measuring atomic.Bool
	var sent, delivered, iqs atomic.Int64
	lat := newLockedHist()
	for _, c := range cs {
		go func() {
			h := newHist()
			defer lat.mergeFrom(h)
			for {
				b, err := c.recv()
				if err != nil {
					return
				}
				if elName(b) != "message" {
					if elName(b) == "iq" && elAttr(b, "type") == "result" && measuring.Load() {
						iqs.Add(1)
					}
					continue
				}
				bd, ok := childText(b, "body")
				if !ok {
					continue
				}
				ts, _, _ := strings.Cut(bd, "|")
				ns, err := strconv.ParseInt(ts, 10, 64)
				if err == nil && measuring.Load() {
					h.add(time.Duration(time.Now().UnixNano() - ns))
					delivered.Add(1)
				}
			}
		}()
	}
	stopAt := time.Now().Add(*flagWarmup + *flagDuration)
	poisson := func(rate float64, fire func(*client)) {
		for {
			u := float64(fastRand(1<<53)+1) / float64(1<<53)
			time.Sleep(time.Duration(-math.Log(u) / rate * float64(time.Second)))
			if !time.Now().Before(stopAt) {
				return
			}
			fire(cs[fastRand(uint64(len(cs)))])
		}
	}
	var wg sync.WaitGroup
	// Several generators so one slow write can't stall the schedule.
	gens := 8
	for g := 0; g < gens; g++ {
		wg.Add(2)
		go func() {
			defer wg.Done()
			poisson(*flagRate/float64(gens), func(c *client) {
				to := bareJID(*flagFirst + int(fastRand(uint64(len(cs)))))
				if measuring.Load() {
					sent.Add(1)
				}
				c.send("<message to='" + to + "' type='chat'><body>" + strconv.FormatInt(time.Now().UnixNano(), 10) + "|" + pad + "</body></message>")
			})
		}()
		go func() {
			defer wg.Done()
			poisson(*flagIQRate/float64(gens), func(c *client) {
				c.send("<iq type='get' id='mp' to='" + *flagDomain + "'><ping xmlns='urn:xmpp:ping'/></iq>")
			})
		}()
	}
	time.Sleep(*flagWarmup)
	measuring.Store(true)
	mStart := time.Now()
	wg.Wait()
	time.Sleep(time.Second) // let the last messages arrive
	measuring.Store(false)
	secs := stopAt.Sub(mStart).Seconds()
	measured(mStart, stopAt)
	closeAll(cs)
	time.Sleep(200 * time.Millisecond)
	lat.mu.Lock()
	sum := lat.h.summary()
	lat.mu.Unlock()
	emit(map[string]any{"users": *flagUsers, "offered_per_s": *flagRate, "iq_offered_per_s": *flagIQRate,
		"messages_sent": sent.Load(), "messages_delivered": delivered.Load(),
		"messages_per_s": round1(float64(delivered.Load()) / secs), "iq_per_s": round1(float64(iqs.Load()) / secs),
		"latency": sum, "seconds": round3(secs)})
}
