-- Reference configuration for reference/run-prosody.sh. @WORK@ is replaced
-- with a temporary directory.
run_as_root = true
pidfile = "@WORK@/prosody.pid"
data_path = "@WORK@/data"
log = { info = "@WORK@/prosody.log"; error = "@WORK@/prosody.err" }
interfaces = { "127.0.0.1" }
modules_enabled = {
  "roster"; "saslauth"; "tls"; "disco"; "carbons"; "pep"; "private";
  "blocklist"; "vcard_legacy"; "version"; "uptime"; "time"; "ping"; "register";
  "mam"; "csi_simple"; "smacks"; "offline"; "external_services";
}
modules_disabled = { "s2s" }
allow_registration = true
min_seconds_between_registrations = 0
c2s_require_encryption = true
authentication = "internal_hashed"
storage = "memory"
c2s_ports = { 5222 }
c2s_direct_tls_ports = { 5223 }
component_ports = { 5347 }
component_interfaces = { "127.0.0.1" }
ssl = { certificate = "@WORK@/certs/conformance.test.crt"; key = "@WORK@/certs/conformance.test.key" }
c2s_direct_tls_ssl = { certificate = "@WORK@/certs/conformance.test.crt"; key = "@WORK@/certs/conformance.test.key" }
external_services = { { type = "stun"; transport = "udp"; host = "stun.conformance.test"; port = 3478 } }
VirtualHost "conformance.test"
Component "conference.conformance.test" "muc"
Component "upload.conformance.test" "http_file_share"
Component "echo.conformance.test"
  component_secret = "s3cret-component"
