// xmppbench: a small, dependency-free XMPP load generator.
//
// Every client does the full sign-in a real chat app does:
//   TCP -> <stream> -> STARTTLS -> TLS -> SASL PLAIN -> stream restart -> resource bind
//   -> (session, if the server lists it) -> initial presence
//
// Scenarios:
//   login    N clients sign in (C at a time) and disconnect. Reports logins/s and sign-in latency.
//   msg      P pairs of signed-in clients play ping-pong: A sends to B, B echoes back to A.
//            Each pair keeps W messages in flight. Reports delivered messages/s and round-trip
//            latency (A -> server -> B -> server -> A). W=1 with few pairs measures latency;
//            many pairs with a bigger W measures throughput.
//   idle     N clients sign in and stay connected for D (so you can read memory per connection).
//
// Users are named <prefix><n>@<domain> with one shared password, n = 1..N.
package main

import (
	"bufio"
	"crypto/tls"
	"encoding/base64"
	"encoding/json"
	"encoding/xml"
	"errors"
	"flag"
	"fmt"
	"io"
	"math"
	"net"
	"os"
	"sort"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"
)

var (
	addr     = flag.String("addr", "127.0.0.1:5222", "server host:port (plain c2s port, STARTTLS)")
	domain   = flag.String("domain", "localhost", "XMPP domain")
	prefix   = flag.String("prefix", "bench", "username prefix")
	password = flag.String("password", "benchpass", "password shared by all test users")
	scenario = flag.String("scenario", "login", "login | msg | idle")
	users    = flag.Int("users", 1000, "login/idle: number of clients")
	conc     = flag.Int("concurrency", 50, "login/idle: sign-ins running at once")
	pairs    = flag.Int("pairs", 10, "msg: number of sender/echo pairs (uses users 1..2*pairs)")
	window   = flag.Int("window", 1, "msg: messages in flight per pair")
	duration = flag.Duration("duration", 30*time.Second, "msg/idle: how long to run")
	warmup   = flag.Duration("warmup", 3*time.Second, "msg: traffic before measuring starts")
	bodySize = flag.Int("body", 100, "msg: message body size in bytes")
	label    = flag.String("label", "", "name for this run in the JSON output")
	jsonOut  = flag.String("json", "", "append a JSON result line to this file")
	timeout  = flag.Duration("timeout", 30*time.Second, "per-step network timeout")
	useTLS   = flag.Bool("tls", true, "use STARTTLS (false = plaintext, for diagnosis only)")
	quickAck = flag.Bool("quickack", false, "set TCP_QUICKACK before every read (diagnosis: rules out delayed-ACK stalls)")
)

// ---------- minimal XMPP client ----------

type element struct {
	Name     string
	Attrs    map[string]string
	Children []*element
	Text     string
}

func (e *element) child(name string) *element {
	for _, c := range e.Children {
		if c.Name == name {
			return c
		}
	}
	return nil
}

type client struct {
	conn net.Conn
	dec  *xml.Decoder
	w    *bufio.Writer
	wmu  sync.Mutex
	jid  string
}

func (c *client) send(s string) error {
	c.wmu.Lock()
	defer c.wmu.Unlock()
	if _, err := c.w.WriteString(s); err != nil {
		return err
	}
	return c.w.Flush()
}

func (c *client) reset(r io.Reader) {
	c.dec = xml.NewDecoder(r)
	c.dec.Strict = false
}

// openStream sends a stream header and reads the server's header plus <stream:features>.
func (c *client) openStream() (*element, error) {
	err := c.send(fmt.Sprintf(`<?xml version='1.0'?><stream:stream to='%s' xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' version='1.0'>`, *domain))
	if err != nil {
		return nil, err
	}
	for {
		tok, err := c.dec.Token()
		if err != nil {
			return nil, err
		}
		if se, ok := tok.(xml.StartElement); ok && se.Name.Local == "stream" {
			break
		}
	}
	f, err := c.next()
	if err != nil {
		return nil, err
	}
	if f.Name != "features" {
		return nil, fmt.Errorf("expected features, got <%s>", f.Name)
	}
	return f, nil
}

// next reads one complete top-level stanza.
func (c *client) next() (*element, error) {
	for {
		tok, err := c.dec.Token()
		if err != nil {
			return nil, err
		}
		switch t := tok.(type) {
		case xml.StartElement:
			return c.readElement(t)
		case xml.EndElement:
			return nil, errors.New("stream closed by server")
		}
	}
}

func (c *client) readElement(se xml.StartElement) (*element, error) {
	e := &element{Name: se.Name.Local, Attrs: map[string]string{}}
	for _, a := range se.Attr {
		e.Attrs[a.Name.Local] = a.Value
	}
	var text strings.Builder
	for {
		tok, err := c.dec.Token()
		if err != nil {
			return nil, err
		}
		switch t := tok.(type) {
		case xml.StartElement:
			ch, err := c.readElement(t)
			if err != nil {
				return nil, err
			}
			e.Children = append(e.Children, ch)
		case xml.CharData:
			text.Write(t)
		case xml.EndElement:
			e.Text = text.String()
			return e, nil
		}
	}
}

func connect(user string) (*client, time.Duration, error) {
	start := time.Now()
	raw, err := net.DialTimeout("tcp", *addr, *timeout)
	if err != nil {
		return nil, 0, err
	}
	if *quickAck {
		raw = quickAckConn{raw.(*net.TCPConn)}
	}
	raw.SetDeadline(time.Now().Add(*timeout))
	c := &client{conn: raw, w: bufio.NewWriter(raw)}
	c.reset(raw)
	fail := func(step string, err error) (*client, time.Duration, error) {
		raw.Close()
		return nil, 0, fmt.Errorf("%s: %w", step, err)
	}

	f, err := c.openStream()
	if err != nil {
		return fail("stream", err)
	}
	if *useTLS {
		if f.child("starttls") == nil {
			return fail("starttls", errors.New("server offers no STARTTLS"))
		}
		c.send(`<starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>`)
		if p, err := c.next(); err != nil || p.Name != "proceed" {
			return fail("starttls", fmt.Errorf("no proceed (%v)", err))
		}
		tc := tls.Client(raw, &tls.Config{ServerName: *domain, InsecureSkipVerify: true})
		if err := tc.Handshake(); err != nil {
			return fail("tls", err)
		}
		c.conn = tc
		c.w = bufio.NewWriter(tc)
		c.reset(tc)

		if _, err = c.openStream(); err != nil {
			return fail("stream2", err)
		}
	}
	authz := base64.StdEncoding.EncodeToString([]byte("\x00" + user + "\x00" + *password))
	c.send(`<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>` + authz + `</auth>`)
	if r, err := c.next(); err != nil || r.Name != "success" {
		name := ""
		if r != nil {
			name = r.Name
		}
		return fail("auth", fmt.Errorf("got <%s> (%v)", name, err))
	}
	c.reset(c.conn)
	f, err = c.openStream()
	if err != nil {
		return fail("stream3", err)
	}
	c.send(`<iq type='set' id='b1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>bench</resource></bind></iq>`)
	for {
		r, err := c.next()
		if err != nil {
			return fail("bind", err)
		}
		if r.Name == "iq" && r.Attrs["id"] == "b1" {
			if r.Attrs["type"] != "result" {
				return fail("bind", errors.New("bind refused"))
			}
			if b := r.child("bind"); b != nil && b.child("jid") != nil {
				c.jid = b.child("jid").Text
			}
			break
		}
	}
	// Legacy session establishment, only when the server asks for it (not optional).
	if s := f.child("session"); s != nil && s.child("optional") == nil {
		c.send(`<iq type='set' id='s1'><session xmlns='urn:ietf:params:xml:ns:xmpp-session'/></iq>`)
		for {
			r, err := c.next()
			if err != nil {
				return fail("session", err)
			}
			if r.Name == "iq" && r.Attrs["id"] == "s1" {
				break
			}
		}
	}
	c.send(`<presence/>`)
	// Signed in once the server echoes our own presence back (proves presence is routed).
	for {
		r, err := c.next()
		if err != nil {
			return fail("presence", err)
		}
		if r.Name == "presence" {
			break
		}
	}
	raw.SetDeadline(time.Time{})
	return c, time.Since(start), nil
}

func (c *client) close() {
	c.send(`</stream:stream>`)
	c.conn.Close()
}

// quickAckConn re-arms TCP_QUICKACK before each read (Linux clears it after a while).
type quickAckConn struct{ *net.TCPConn }

func (q quickAckConn) Read(b []byte) (int, error) {
	if rc, err := q.SyscallConn(); err == nil {
		rc.Control(func(fd uintptr) { syscall.SetsockoptInt(int(fd), syscall.IPPROTO_TCP, syscall.TCP_QUICKACK, 1) })
	}
	return q.TCPConn.Read(b)
}

func username(n int) string { return fmt.Sprintf("%s%d", *prefix, n) }

// ---------- stats ----------

type hist struct {
	mu sync.Mutex
	v  []float64 // milliseconds
}

func (h *hist) add(d time.Duration) {
	h.mu.Lock()
	h.v = append(h.v, float64(d.Microseconds())/1000)
	h.mu.Unlock()
}

func (h *hist) summary() map[string]float64 {
	h.mu.Lock()
	defer h.mu.Unlock()
	out := map[string]float64{"count": float64(len(h.v))}
	if len(h.v) == 0 {
		return out
	}
	s := append([]float64(nil), h.v...)
	sort.Float64s(s)
	q := func(p float64) float64 { return s[int(math.Min(float64(len(s)-1), p*float64(len(s))))] }
	sum := 0.0
	for _, x := range s {
		sum += x
	}
	out["mean_ms"] = round(sum / float64(len(s)))
	out["p50_ms"] = round(q(0.50))
	out["p95_ms"] = round(q(0.95))
	out["p99_ms"] = round(q(0.99))
	out["max_ms"] = round(s[len(s)-1])
	return out
}

func round(x float64) float64 { return math.Round(x*100) / 100 }

func emit(result map[string]any) {
	result["label"] = *label
	result["scenario"] = *scenario
	result["addr"] = *addr
	result["time"] = time.Now().UTC().Format(time.RFC3339)
	b, _ := json.Marshal(result)
	fmt.Println(string(b))
	if *jsonOut != "" {
		f, err := os.OpenFile(*jsonOut, os.O_CREATE|os.O_APPEND|os.O_WRONLY, 0o644)
		if err == nil {
			f.Write(append(b, '\n'))
			f.Close()
		}
	}
}

// signInMany signs in users first..first+n-1, conc at a time.
func signInMany(first, n int, keep bool) ([]*client, *hist, int64, time.Duration) {
	lat := &hist{}
	var failures int64
	var firstErr atomic.Value
	clients := make([]*client, n)
	sem := make(chan struct{}, *conc)
	var wg sync.WaitGroup
	start := time.Now()
	for i := 0; i < n; i++ {
		wg.Add(1)
		sem <- struct{}{}
		go func(i int) {
			defer wg.Done()
			defer func() { <-sem }()
			c, d, err := connect(username(first + i))
			if err != nil {
				atomic.AddInt64(&failures, 1)
				firstErr.CompareAndSwap(nil, err.Error())
				return
			}
			lat.add(d)
			if keep {
				clients[i] = c
			} else {
				c.close()
			}
		}(i)
	}
	wg.Wait()
	if e := firstErr.Load(); e != nil {
		fmt.Fprintln(os.Stderr, "first sign-in error:", e)
	}
	return clients, lat, failures, time.Since(start)
}

func runLogin() {
	_, lat, fails, took := signInMany(1, *users, false)
	ok := float64(*users) - float64(fails)
	emit(map[string]any{
		"users": *users, "concurrency": *conc, "failures": fails,
		"seconds":     round(took.Seconds()),
		"logins_per_s": round(ok / took.Seconds()),
		"latency":     lat.summary(),
	})
}

func runIdle() {
	clients, lat, fails, took := signInMany(1, *users, true)
	fmt.Fprintf(os.Stderr, "%d connected (%d failed) in %.1fs; holding for %s\n", *users-int(fails), fails, took.Seconds(), *duration)
	// Keep the streams alive with whitespace pings.
	stop := time.After(*duration)
	tick := time.NewTicker(20 * time.Second)
	for done := false; !done; {
		select {
		case <-stop:
			done = true
		case <-tick.C:
			for _, c := range clients {
				if c != nil {
					c.send(" ")
				}
			}
		}
	}
	for _, c := range clients {
		if c != nil {
			c.close()
		}
	}
	emit(map[string]any{"users": *users, "failures": fails, "connect_seconds": round(took.Seconds()), "latency": lat.summary()})
}

func runMsg() {
	n := *pairs * 2
	clients, _, fails, _ := signInMany(1, n, true)
	if fails > 0 {
		fmt.Fprintf(os.Stderr, "%d of %d clients failed to sign in\n", fails, n)
		os.Exit(1)
	}
	body := strings.Repeat("x", *bodySize)
	rtt := &hist{}
	var delivered, measuring int64
	var wg sync.WaitGroup
	stopAt := time.Now().Add(*warmup + *duration)
	var errs int64

	for p := 0; p < *pairs; p++ {
		a, b := clients[2*p], clients[2*p+1]
		aj, bj := username(2*p+1)+"@"+*domain, username(2*p+2)+"@"+*domain
		// B: echo every message straight back to A.
		go func() {
			for {
				m, err := b.next()
				if err != nil {
					return
				}
				if m.Name == "message" {
					if bd := m.child("body"); bd != nil {
						atomic.AddInt64(&delivered, boolInt(atomic.LoadInt64(&measuring) == 1))
						b.send(fmt.Sprintf(`<message to='%s' type='chat' id='r'><body>%s</body></message>`, aj, bd.Text))
					}
				}
			}
		}()
		// A: keep W messages in flight; each body starts with its send time.
		wg.Add(1)
		go func() {
			defer wg.Done()
			sendOne := func() error {
				t := strconv.FormatInt(time.Now().UnixNano(), 10)
				return a.send(fmt.Sprintf(`<message to='%s' type='chat' id='m'><body>%s|%s</body></message>`, bj, t, body))
			}
			for i := 0; i < *window; i++ {
				sendOne()
			}
			a.conn.SetReadDeadline(stopAt.Add(*timeout))
			for time.Now().Before(stopAt) {
				m, err := a.next()
				if err != nil {
					atomic.AddInt64(&errs, 1)
					return
				}
				if m.Name != "message" {
					continue
				}
				bd := m.child("body")
				if bd == nil {
					continue
				}
				ts, _, _ := strings.Cut(bd.Text, "|")
				ns, err := strconv.ParseInt(ts, 10, 64)
				if err != nil {
					continue
				}
				if atomic.LoadInt64(&measuring) == 1 {
					rtt.add(time.Duration(time.Now().UnixNano() - ns))
					atomic.AddInt64(&delivered, 1)
				}
				sendOne()
			}
		}()
	}
	time.Sleep(*warmup)
	atomic.StoreInt64(&measuring, 1)
	mStart := time.Now()
	wg.Wait()
	secs := time.Since(mStart).Seconds()
	atomic.StoreInt64(&measuring, 0)
	for _, c := range clients {
		c.close()
	}
	emit(map[string]any{
		"pairs": *pairs, "window": *window, "body_bytes": *bodySize, "seconds": round(secs),
		"messages_delivered":      delivered,
		"messages_per_s":          round(float64(delivered) / secs),
		"round_trips_per_s":       round(float64(rtt.summary()["count"]) / secs),
		"round_trip_latency":      rtt.summary(),
		"pair_errors":             errs,
	})
}

func boolInt(b bool) int64 {
	if b {
		return 1
	}
	return 0
}


func main() {
	flag.Parse()
	switch *scenario {
	case "login":
		runLogin()
	case "msg":
		runMsg()
	case "idle":
		runIdle()
	default:
		fmt.Fprintln(os.Stderr, "unknown scenario", *scenario)
		os.Exit(2)
	}
}
