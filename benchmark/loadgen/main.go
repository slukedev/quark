// xmppbench is a dependency-free XMPP load generator for comparing servers.
//
// Every client signs in the way a chat app does (TCP, STARTTLS, TLS 1.3, SASL, bind,
// initial presence) and every measurement is checked: lost or late stanzas are counted, not
// ignored. See ../README.md for what each scenario means.
package main

import (
	"flag"
	"fmt"
	"os"
	"runtime"
	"strconv"
	"strings"
	"time"
)

var (
	flagAddr     = flag.String("addr", "127.0.0.1:5222", "server host:port (STARTTLS port)")
	flagDomain   = flag.String("domain", "localhost", "XMPP domain")
	flagPrefix   = flag.String("prefix", "bench", "username prefix: users are <prefix><n>@<domain>")
	flagPassword = flag.String("password", "benchpass", "password shared by all test users")
	flagMech     = flag.String("mech", "auto", "SASL mechanism: auto (strongest SCRAM offered) | PLAIN | SCRAM-SHA-1 | SCRAM-SHA-256 | SCRAM-SHA-512")
	flagTLS      = flag.Bool("tls", true, "use STARTTLS (false: plaintext, for diagnosis only)")
	flagTimeout  = flag.Duration("timeout", 30*time.Second, "network timeout for each sign-in step")
	flagLabel    = flag.String("label", "", "name for this run in the JSON output")
	flagJSON     = flag.String("json", "", "also append JSON result lines to this file")
	flagScenario = flag.String("scenario", "login", "login | pingpong | rate | muc | presence | presence-setup | mam | offline | iq | resume | idle | mixed")

	flagFirst = flag.Int("first", 1, "first user number")
	flagUsers = flag.Int("users", 1000, "login, idle, mixed, resume: number of clients")
	flagConc  = flag.Int("concurrency", 50, "sign-ins running at once")

	flagPairs    = flag.Int("pairs", 10, "pingpong, rate: sender/receiver pairs")
	flagWindow   = flag.Int("window", 1, "pingpong, iq: requests in flight per client")
	flagDuration = flag.Duration("duration", 20*time.Second, "how long to measure")
	flagWarmup   = flag.Duration("warmup", 3*time.Second, "traffic before measuring starts")
	flagBody     = flag.Int("body", 100, "message body size in bytes")

	flagRates = flag.String("rates", "", "rate, muc, presence: offered rates to step through (per second, comma separated)")
	flagStep  = flag.Duration("step", 10*time.Second, "rate, muc, presence: measurement time per step")
	flagSLO   = flag.Float64("slo", 100, "rate, muc, presence: a step passes when p99 latency is under this many ms and nothing is lost")

	flagRooms     = flag.Int("rooms", 10, "muc: rooms")
	flagMembers   = flag.Int("members", 20, "muc: members per room")
	flagMUCDomain = flag.String("muc-domain", "", "muc: group chat service domain")

	flagContacts = flag.Int("contacts", 20, "presence: contacts per user (users form groups of contacts+1)")

	flagArchive  = flag.Int("archive", 1000, "mam: messages in each querier's archive")
	flagQueriers = flag.Int("queriers", 20, "mam, offline: clients querying / receiving")
	flagPage     = flag.Int("page", 50, "mam: messages per page")
	flagFill     = flag.String("fill", "auto", "mam: top up archives to -archive: auto (when the server reports a count) | always (also when it doesn't) | never")
	flagOffline  = flag.Int("offline", 50, "offline: messages waiting for each receiver")
	flagRounds   = flag.Int("rounds", 3, "offline, resume: rounds")

	flagRate   = flag.Float64("rate", 200, "mixed: chat messages per second across all users")
	flagIQRate = flag.Float64("iq-rate", 50, "mixed: pings per second across all users")
)

func baseOptions() *options {
	return &options{
		addr: *flagAddr, domain: *flagDomain, password: *flagPassword, mech: *flagMech,
		resource: "bench", tls: *flagTLS, presence: true, timeout: *flagTimeout,
	}
}

func username(n int) string { return *flagPrefix + strconv.Itoa(n) }
func bareJID(n int) string  { return username(n) + "@" + *flagDomain }

func parseRates() []float64 {
	var out []float64
	for _, s := range strings.Split(*flagRates, ",") {
		s = strings.TrimSpace(s)
		if s == "" {
			continue
		}
		v, err := strconv.ParseFloat(s, 64)
		if err != nil {
			fmt.Fprintln(os.Stderr, "bad -rates:", err)
			os.Exit(2)
		}
		out = append(out, v)
	}
	if len(out) == 0 {
		fmt.Fprintln(os.Stderr, "-rates is required for this scenario")
		os.Exit(2)
	}
	return out
}

func main() {
	flag.Parse()
	runtime.GOMAXPROCS(runtime.NumCPU())
	scenarios := map[string]func(){
		"login":          runLogin,
		"pingpong":       runPingPong,
		"rate":           runRate,
		"muc":            runMUC,
		"presence":       runPresence,
		"presence-setup": runPresenceSetup,
		"mam":            runMAM,
		"offline":        runOffline,
		"iq":             runIQ,
		"resume":         runResume,
		"idle":           runIdle,
		"mixed":          runMixed,
	}
	f, ok := scenarios[*flagScenario]
	if !ok {
		fmt.Fprintln(os.Stderr, "unknown scenario", *flagScenario)
		os.Exit(2)
	}
	f()
}
