package main

import (
	"bufio"
	"bytes"
	"crypto/hmac"
	"crypto/pbkdf2"
	"crypto/rand"
	"crypto/sha1"
	"crypto/sha256"
	"crypto/sha512"
	"crypto/tls"
	"encoding/base64"
	"encoding/xml"
	"errors"
	"fmt"
	"hash"
	"io"
	"net"
	"strconv"
	"strings"
	"sync"
	"time"
)

// ---------- framing ----------

// framer cuts a client stream into top-level elements without building a DOM. Parsing every
// stanza with encoding/xml would make the load generator, not the server, the bottleneck.
type framer struct {
	r     io.Reader
	buf   []byte
	start int // first unconsumed byte
	end   int // end of valid data
	scan  int // where scanning resumes
	elem  int // start of the element being collected, or -1
	depth int // 0 before the stream header, 1 inside the stream, 2+ inside a stanza
}

var errStreamClosed = errors.New("stream closed by server")

func newFramer(r io.Reader) *framer {
	return &framer{r: r, buf: make([]byte, 16<<10), elem: -1}
}

// reset starts a new stream (after STARTTLS or SASL) on r.
func (f *framer) reset(r io.Reader) {
	f.r = r
	f.start, f.end, f.scan, f.elem, f.depth = 0, 0, 0, -1, 0
}

func (f *framer) fill() error {
	keep := f.start
	if f.elem >= 0 && f.elem < keep {
		keep = f.elem
	}
	if keep > 0 {
		n := copy(f.buf, f.buf[keep:f.end])
		f.end = n
		f.start -= keep
		f.scan -= keep
		if f.elem >= 0 {
			f.elem -= keep
		}
	}
	if f.end == len(f.buf) {
		nb := make([]byte, 2*len(f.buf))
		copy(nb, f.buf[:f.end])
		f.buf = nb
	}
	n, err := f.r.Read(f.buf[f.end:])
	f.end += n
	if n > 0 {
		return nil
	}
	if err == nil {
		err = io.ErrNoProgress
	}
	return err
}

// next returns the next top-level element (or the stream header, as an open tag). The slice is
// valid until the following call.
func (f *framer) next() ([]byte, error) {
	for {
		lt := bytes.IndexByte(f.buf[f.scan:f.end], '<')
		if lt < 0 {
			f.scan = f.end
			if f.elem < 0 {
				f.start = f.end // whitespace keepalives between stanzas
			}
			if err := f.fill(); err != nil {
				return nil, err
			}
			continue
		}
		tagStart := f.scan + lt
		gt := tagEnd(f.buf[tagStart:f.end])
		if gt < 0 {
			if f.elem < 0 {
				f.start = tagStart
			}
			f.scan = tagStart
			if err := f.fill(); err != nil {
				return nil, err
			}
			continue
		}
		end := tagStart + gt + 1
		f.scan = end
		tag := f.buf[tagStart:end]
		switch {
		case len(tag) > 1 && (tag[1] == '?' || tag[1] == '!'):
			if f.elem < 0 {
				f.start = end
			}
		case len(tag) > 1 && tag[1] == '/':
			f.depth--
			if f.depth == 0 {
				return nil, errStreamClosed
			}
			if f.depth == 1 && f.elem >= 0 {
				el := f.buf[f.elem:end]
				f.elem, f.start = -1, end
				return el, nil
			}
		default:
			self := tag[len(tag)-2] == '/'
			switch f.depth {
			case 0:
				f.depth = 1
				f.start = end
				return tag, nil
			case 1:
				if self {
					f.start = end
					return tag, nil
				}
				f.elem = tagStart
				f.depth = 2
			default:
				if !self {
					f.depth++
				}
			}
		}
	}
}

// tagEnd finds the '>' that closes the tag at b[0], skipping quoted attribute values.
func tagEnd(b []byte) int {
	var q byte
	for i := 1; i < len(b); i++ {
		c := b[i]
		switch {
		case q != 0:
			if c == q {
				q = 0
			}
		case c == '"' || c == '\'':
			q = c
		case c == '>':
			return i
		}
	}
	return -1
}

// ---------- looking into raw elements ----------

func elName(b []byte) string {
	i := 1
	for i < len(b) && !isSpace(b[i]) && b[i] != '>' && b[i] != '/' {
		i++
	}
	n := string(b[1:i])
	if c := strings.IndexByte(n, ':'); c >= 0 {
		n = n[c+1:]
	}
	return n
}

func isSpace(c byte) bool { return c == ' ' || c == '\t' || c == '\n' || c == '\r' }

// elAttr reads an attribute of the outermost tag.
func elAttr(b []byte, name string) string {
	end := tagEnd(b)
	if end < 0 {
		return ""
	}
	t := b[:end]
	for i := 0; i < len(t); {
		j := bytes.Index(t[i:], []byte(name+"="))
		if j < 0 {
			return ""
		}
		p := i + j
		if p > 0 && isSpace(t[p-1]) && p+len(name)+1 < len(t) {
			q := t[p+len(name)+1]
			v := t[p+len(name)+2:]
			if k := bytes.IndexByte(v, q); k >= 0 {
				return unescape(string(v[:k]))
			}
			return ""
		}
		i = p + 1
	}
	return ""
}

// childText returns the text of the first <name> child (any namespace), or "", false.
func childText(b []byte, name string) (string, bool) {
	open := []byte("<" + name)
	for i := 0; ; {
		j := bytes.Index(b[i:], open)
		if j < 0 {
			return "", false
		}
		p := i + j + len(open)
		if p < len(b) && (b[p] == '>' || isSpace(b[p]) || b[p] == '/') {
			e := tagEnd(b[i+j:])
			if e < 0 {
				return "", false
			}
			s := i + j + e + 1
			if b[i+j+e-1] == '/' {
				return "", true
			}
			k := bytes.Index(b[s:], []byte("</"+name+">"))
			if k < 0 {
				return "", false
			}
			return unescape(string(b[s : s+k])), true
		}
		i = p
	}
}

func has(b []byte, s string) bool { return bytes.Contains(b, []byte(s)) }

var unescaper = strings.NewReplacer("&lt;", "<", "&gt;", ">", "&quot;", `"`, "&apos;", "'", "&amp;", "&")

func unescape(s string) string {
	if strings.IndexByte(s, '&') < 0 {
		return s
	}
	return unescaper.Replace(s)
}

var escaper = strings.NewReplacer("&", "&amp;", "<", "&lt;", ">", "&gt;", `"`, "&quot;", "'", "&apos;")

func esc(s string) string { return escaper.Replace(s) }

// tree is a small DOM for the few places that need one (stream features, SASL).
type tree struct {
	Name     string
	Space    string
	Attrs    map[string]string
	Children []*tree
	Text     string
}

func (t *tree) child(name string) *tree {
	for _, c := range t.Children {
		if c.Name == name {
			return c
		}
	}
	return nil
}

func parseTree(b []byte) (*tree, error) {
	d := xml.NewDecoder(bytes.NewReader(b))
	d.Strict = false
	var stack []*tree
	for {
		tok, err := d.Token()
		if err != nil {
			if len(stack) > 0 {
				return stack[0], nil
			}
			return nil, err
		}
		switch t := tok.(type) {
		case xml.StartElement:
			n := &tree{Name: t.Name.Local, Space: t.Name.Space, Attrs: map[string]string{}}
			for _, a := range t.Attr {
				n.Attrs[a.Name.Local] = a.Value
			}
			if len(stack) > 0 {
				p := stack[len(stack)-1]
				p.Children = append(p.Children, n)
			}
			stack = append(stack, n)
		case xml.CharData:
			if len(stack) > 0 {
				stack[len(stack)-1].Text += string(t)
			}
		case xml.EndElement:
			if len(stack) == 1 {
				return stack[0], nil
			}
			stack = stack[:len(stack)-1]
		}
	}
}

// ---------- client ----------

type options struct {
	addr     string
	domain   string
	password string
	mech     string // auto | PLAIN | SCRAM-SHA-1 | SCRAM-SHA-256 | SCRAM-SHA-512
	resource string
	tls      bool
	sm       bool // enable stream management with resumption (XEP-0198)
	presence bool // send initial presence and wait for its echo
	timeout  time.Duration
	tap      func(c *client, b []byte) // sees every stanza recv returns
}

type client struct {
	o     *options
	user  string
	jid   string
	raw   net.Conn
	conn  net.Conn
	fr    *framer
	w     *bufio.Writer
	wmu   sync.Mutex
	mech  string
	smID  string
	smIn  uint32 // stanzas received since <enabled/>, for <a h=''/>
	smOn  bool
	feats *tree
}

// phases of a sign-in, for the login breakdown.
type phases struct {
	TCP, TLS, Auth, Bind, Presence, Total time.Duration
	ClientHash                            time.Duration // PBKDF2 done by this client (cache miss)
}

func (c *client) send(s string) error {
	c.wmu.Lock()
	defer c.wmu.Unlock()
	if _, err := c.w.WriteString(s); err != nil {
		return err
	}
	return c.w.Flush()
}

// sendNoFlush queues s; flush() sends everything queued.
func (c *client) sendNoFlush(s string) {
	c.wmu.Lock()
	c.w.WriteString(s)
	c.wmu.Unlock()
}

func (c *client) flush() error {
	c.wmu.Lock()
	defer c.wmu.Unlock()
	return c.w.Flush()
}

// recv returns the next stanza, answering stream-management requests on the way.
func (c *client) recv() ([]byte, error) {
	for {
		b, err := c.fr.next()
		if err != nil {
			return nil, err
		}
		if c.smOn {
			switch elName(b) {
			case "r":
				c.send(fmt.Sprintf("<a xmlns='urn:xmpp:sm:3' h='%d'/>", c.smIn))
				continue
			case "a":
				continue
			case "message", "presence", "iq":
				c.smIn++
			}
		}
		if c.o.tap != nil {
			c.o.tap(c, b)
		}
		return b, nil
	}
}

// recvUntil reads stanzas until pred matches one.
func (c *client) recvUntil(pred func([]byte) bool) ([]byte, error) {
	for {
		b, err := c.recv()
		if err != nil {
			return nil, err
		}
		if pred(b) {
			return b, nil
		}
	}
}

func (c *client) openStream() error {
	err := c.send(fmt.Sprintf(`<?xml version='1.0'?><stream:stream to='%s' xmlns='jabber:client' xmlns:stream='http://etherx.jabber.org/streams' version='1.0'>`, c.o.domain))
	if err != nil {
		return err
	}
	h, err := c.fr.next()
	if err != nil {
		return err
	}
	if elName(h) != "stream" {
		return fmt.Errorf("expected stream header, got <%s>", elName(h))
	}
	f, err := c.fr.next()
	if err != nil {
		return err
	}
	if elName(f) != "features" {
		return fmt.Errorf("expected features, got %.200s", f)
	}
	c.feats, err = parseTree(f)
	return err
}

func (c *client) mechanisms() []string {
	var out []string
	if m := c.feats.child("mechanisms"); m != nil {
		for _, x := range m.Children {
			out = append(out, strings.TrimSpace(x.Text))
		}
	}
	return out
}

func pickMech(want string, offered []string) (string, error) {
	has := func(m string) bool {
		for _, o := range offered {
			if o == m {
				return true
			}
		}
		return false
	}
	if want != "auto" {
		if !has(want) {
			return "", fmt.Errorf("server does not offer %s (offers %v)", want, offered)
		}
		return want, nil
	}
	for _, m := range []string{"SCRAM-SHA-512", "SCRAM-SHA-256", "SCRAM-SHA-1", "PLAIN"} {
		if has(m) {
			return m, nil
		}
	}
	return "", fmt.Errorf("no usable mechanism in %v", offered)
}

// dial opens TCP, negotiates TLS and authenticates. Bind and presence are separate so that
// resumption can reuse the first part.
func dial(o *options, user string, ph *phases) (*client, error) {
	t0 := time.Now()
	raw, err := net.DialTimeout("tcp", o.addr, o.timeout)
	if err != nil {
		return nil, err
	}
	if tc, ok := raw.(*net.TCPConn); ok {
		tc.SetNoDelay(true)
	}
	raw.SetDeadline(time.Now().Add(o.timeout))
	c := &client{o: o, user: user, raw: raw, conn: raw, fr: newFramer(raw), w: bufio.NewWriterSize(raw, 8<<10)}
	fail := func(step string, err error) (*client, error) {
		raw.Close()
		return nil, fmt.Errorf("%s: %w", step, err)
	}
	if err := c.openStream(); err != nil {
		return fail("stream", err)
	}
	t1 := time.Now()
	if o.tls {
		if c.feats.child("starttls") == nil {
			return fail("starttls", errors.New("server offers no STARTTLS"))
		}
		c.send(`<starttls xmlns='urn:ietf:params:xml:ns:xmpp-tls'/>`)
		p, err := c.fr.next()
		if err != nil || elName(p) != "proceed" {
			return fail("starttls", fmt.Errorf("no proceed (%v)", err))
		}
		tc := tls.Client(raw, &tls.Config{ServerName: o.domain, InsecureSkipVerify: true})
		if err := tc.Handshake(); err != nil {
			return fail("tls", err)
		}
		c.conn = tc
		c.w = bufio.NewWriterSize(tc, 8<<10)
		c.fr.reset(tc)
		if err := c.openStream(); err != nil {
			return fail("stream2", err)
		}
	}
	t2 := time.Now()
	mech, err := pickMech(o.mech, c.mechanisms())
	if err != nil {
		return fail("auth", err)
	}
	c.mech = mech
	var hashed time.Duration
	if mech == "PLAIN" {
		authz := base64.StdEncoding.EncodeToString([]byte("\x00" + user + "\x00" + o.password))
		c.send(`<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='PLAIN'>` + authz + `</auth>`)
		r, err := c.fr.next()
		if err != nil || elName(r) != "success" {
			return fail("auth", fmt.Errorf("%.200s (%v)", r, err))
		}
	} else {
		if hashed, err = c.scram(mech, user, o.password); err != nil {
			return fail("auth", err)
		}
	}
	c.fr.reset(c.conn)
	if err := c.openStream(); err != nil {
		return fail("stream3", err)
	}
	t3 := time.Now()
	if ph != nil {
		ph.TCP, ph.TLS, ph.Auth, ph.ClientHash = t1.Sub(t0), t2.Sub(t1), t3.Sub(t2)-hashed, hashed
	}
	return c, nil
}

// connect does the whole sign-in a chat app does: TLS, SASL, bind, optional stream
// management, initial presence (waiting for its echo, which proves presence is routed).
func connect(o *options, user string) (*client, phases, error) {
	var ph phases
	t0 := time.Now()
	c, err := dial(o, user, &ph)
	if err != nil {
		return nil, ph, err
	}
	fail := func(step string, err error) (*client, phases, error) {
		c.conn.Close()
		return nil, ph, fmt.Errorf("%s: %w", step, err)
	}
	t3 := time.Now()
	res := o.resource
	c.send(`<iq type='set' id='b1'><bind xmlns='urn:ietf:params:xml:ns:xmpp-bind'><resource>` + res + `</resource></bind></iq>`)
	r, err := c.recvUntil(func(b []byte) bool { return elName(b) == "iq" && elAttr(b, "id") == "b1" })
	if err != nil {
		return fail("bind", err)
	}
	if elAttr(r, "type") != "result" {
		return fail("bind", fmt.Errorf("refused: %.200s", r))
	}
	c.jid, _ = childText(r, "jid")
	if s := c.feats.child("session"); s != nil && s.child("optional") == nil {
		c.send(`<iq type='set' id='s1'><session xmlns='urn:ietf:params:xml:ns:xmpp-session'/></iq>`)
		if _, err := c.recvUntil(func(b []byte) bool { return elName(b) == "iq" && elAttr(b, "id") == "s1" }); err != nil {
			return fail("session", err)
		}
	}
	if o.sm {
		if err := c.enableSM(); err != nil {
			return fail("sm", err)
		}
	}
	t4 := time.Now()
	if o.presence {
		c.send(`<presence/>`)
		if _, err := c.recvUntil(func(b []byte) bool {
			return elName(b) == "presence" && strings.HasPrefix(elAttr(b, "from"), c.jid)
		}); err != nil {
			return fail("presence", err)
		}
	}
	t5 := time.Now()
	c.raw.SetDeadline(time.Time{})
	ph.Bind, ph.Presence, ph.Total = t4.Sub(t3), t5.Sub(t4), t5.Sub(t0)-ph.ClientHash
	return c, ph, nil
}

func (c *client) enableSM() error {
	if c.feats.child("sm") == nil {
		return errors.New("server does not offer stream management")
	}
	c.send(`<enable xmlns='urn:xmpp:sm:3' resume='true'/>`)
	r, err := c.recvUntil(func(b []byte) bool { n := elName(b); return n == "enabled" || n == "failed" })
	if err != nil {
		return err
	}
	if elName(r) != "enabled" {
		return fmt.Errorf("refused: %.200s", r)
	}
	c.smID = elAttr(r, "id")
	c.smOn = true
	return nil
}

// resume reconnects a dropped session with XEP-0198 instead of signing in again.
func resume(o *options, old *client) (*client, phases, error) {
	var ph phases
	t0 := time.Now()
	c, err := dial(o, old.user, &ph)
	if err != nil {
		return nil, ph, err
	}
	t3 := time.Now()
	c.send(fmt.Sprintf(`<resume xmlns='urn:xmpp:sm:3' h='%d' previd='%s'/>`, old.smIn, esc(old.smID)))
	r, err := c.fr.next()
	if err != nil {
		c.conn.Close()
		return nil, ph, err
	}
	if elName(r) != "resumed" {
		c.conn.Close()
		return nil, ph, fmt.Errorf("resume refused: %.200s", r)
	}
	c.smOn, c.smID, c.smIn, c.jid = true, old.smID, old.smIn, old.jid
	c.raw.SetDeadline(time.Time{})
	ph.Bind = time.Since(t3)
	ph.Total = time.Since(t0) - ph.ClientHash
	return c, ph, nil
}

func (c *client) close() {
	c.send(`</stream:stream>`)
	c.conn.Close()
}

// drop vanishes without closing the stream, like a phone losing its network.
func (c *client) drop() { c.raw.Close() }

// iq sends an IQ and waits for its reply, skipping anything else.
func (c *client) iq(id, xml string) ([]byte, error) {
	if err := c.send(xml); err != nil {
		return nil, err
	}
	return c.recvUntil(func(b []byte) bool { return elName(b) == "iq" && elAttr(b, "id") == id })
}

// ---------- SCRAM ----------

// The salted password is what real clients keep between sign-ins (Conversations, Monal and
// Dino all do), so a cache hit is the realistic case. Misses are timed and subtracted.
var scramCache sync.Map // key: mech|user|salt|iter -> []byte

func scramHash(mech string) func() hash.Hash {
	switch mech {
	case "SCRAM-SHA-1":
		return sha1.New
	case "SCRAM-SHA-512":
		return sha512.New
	default:
		return sha256.New
	}
}

func hmacSum(h func() hash.Hash, key []byte, msg string) []byte {
	m := hmac.New(h, key)
	m.Write([]byte(msg))
	return m.Sum(nil)
}

func (c *client) scram(mech, user, pass string) (time.Duration, error) {
	h := scramHash(mech)
	nb := make([]byte, 18)
	rand.Read(nb)
	cnonce := base64.RawStdEncoding.EncodeToString(nb)
	bare := "n=" + strings.NewReplacer("=", "=3D", ",", "=2C").Replace(user) + ",r=" + cnonce
	c.send(`<auth xmlns='urn:ietf:params:xml:ns:xmpp-sasl' mechanism='` + mech + `'>` +
		base64.StdEncoding.EncodeToString([]byte("n,,"+bare)) + `</auth>`)
	ch, err := c.fr.next()
	if err != nil {
		return 0, err
	}
	if elName(ch) != "challenge" {
		return 0, fmt.Errorf("expected challenge, got %.200s", ch)
	}
	txt, _ := childTextSelf(ch)
	sf, err := base64.StdEncoding.DecodeString(strings.TrimSpace(txt))
	if err != nil {
		return 0, err
	}
	serverFirst := string(sf)
	var nonce, salt64 string
	iter := 0
	for _, part := range strings.Split(serverFirst, ",") {
		if len(part) < 2 {
			continue
		}
		switch part[:2] {
		case "r=":
			nonce = part[2:]
		case "s=":
			salt64 = part[2:]
		case "i=":
			iter, _ = strconv.Atoi(part[2:])
		}
	}
	if !strings.HasPrefix(nonce, cnonce) || iter == 0 {
		return 0, fmt.Errorf("bad server-first %q", serverFirst)
	}
	salt, err := base64.StdEncoding.DecodeString(salt64)
	if err != nil {
		return 0, err
	}
	var hashed time.Duration
	key := mech + "|" + user + "|" + salt64 + "|" + strconv.Itoa(iter)
	var salted []byte
	if v, ok := scramCache.Load(key); ok {
		salted = v.([]byte)
	} else {
		t := time.Now()
		salted, err = pbkdf2.Key(h, pass, salt, iter, h().Size())
		if err != nil {
			return 0, err
		}
		hashed = time.Since(t)
		scramCache.Store(key, salted)
	}
	clientKey := hmacSum(h, salted, "Client Key")
	sk := h()
	sk.Write(clientKey)
	storedKey := sk.Sum(nil)
	finalNoProof := "c=biws,r=" + nonce
	authMsg := bare + "," + serverFirst + "," + finalNoProof
	sig := hmacSum(h, storedKey, authMsg)
	proof := make([]byte, len(clientKey))
	for i := range clientKey {
		proof[i] = clientKey[i] ^ sig[i]
	}
	final := finalNoProof + ",p=" + base64.StdEncoding.EncodeToString(proof)
	c.send(`<response xmlns='urn:ietf:params:xml:ns:xmpp-sasl'>` + base64.StdEncoding.EncodeToString([]byte(final)) + `</response>`)
	r, err := c.fr.next()
	if err != nil {
		return hashed, err
	}
	if elName(r) != "success" {
		return hashed, fmt.Errorf("%.200s", r)
	}
	return hashed, nil
}

// childTextSelf returns the text content of a simple element like <challenge>abc</challenge>.
func childTextSelf(b []byte) (string, bool) {
	e := tagEnd(b)
	if e < 0 || b[e-1] == '/' {
		return "", false
	}
	k := bytes.LastIndex(b, []byte("</"))
	if k <= e {
		return "", false
	}
	return string(b[e+1 : k]), true
}
