/**
 * @name Blocking call on the async runtime
 * @description A blocking standard-library call (sleep, file or socket I/O, DNS lookup, process
 *              wait, channel receive or thread join) made directly inside async code stalls a
 *              Tokio worker thread, and with it every connection scheduled on that thread.
 *              Use the tokio equivalent, or move the work into `tokio::task::spawn_blocking`.
 * @kind problem
 * @problem.severity warning
 * @precision high
 * @id quark/rust/blocking-call-in-async
 * @tags reliability
 *       performance
 *       concurrency
 *       external/cwe/cwe-400
 */

import rust

/**
 * Holds if `n` runs directly on the async runtime: the nearest enclosing function, closure or
 * block that starts a new execution context is async. A synchronous closure (such as the one
 * passed to `spawn_blocking`) or a nested synchronous `fn` ends the search.
 */
predicate onAsyncRuntime(AstNode n) {
  exists(AstNode p | p = n.getParentNode() |
    p.(Function).isAsync()
    or
    p.(ClosureExpr).isAsync()
    or
    p instanceof AsyncBlockExpr
    or
    not p instanceof Function and
    not p instanceof ClosureExpr and
    not p instanceof AsyncBlockExpr and
    onAsyncRuntime(p)
  )
}

/**
 * Holds if `n` is test code, where blocking setup is harmless: a `mod tests` block, a `tests/`
 * directory or the test harness crate.
 */
predicate isTestCode(AstNode n) {
  exists(Module m | m.getName().getText() = "tests" | n.getParentNode+() = m)
  or
  n.getLocation().getFile().getRelativePath().regexpMatch("(?:.*/)?tests/.*|crates/testkit/.*")
}

/**
 * Gets a description of why the function at canonical path `path` blocks. Standard-library
 * items live in internal modules (`std::thread::functions::sleep`), so each pattern allows
 * extra path segments between the public module and the item.
 */
bindingset[path]
string blockingReason(string path) {
  path.regexpMatch("std::thread(?:::\\w+)*::sleep(?:_ms|_until)?") and result = "sleeps the thread"
  or
  // Free functions in std::fs all touch the file system. Builder setters and metadata accessors
  // (OpenOptions::write, Metadata::len, ...) do not, so only the calls that do I/O count.
  (
    path.regexpMatch("std::fs(?:::\\w+)*::[a-z_]+")
    or
    path.regexpMatch("<std::fs(?:::\\w+)*::File(?: as [^>]+)?>::.*")
    or
    path.regexpMatch("<std::fs(?:::\\w+)*::(?:OpenOptions|DirBuilder)(?: as [^>]+)?>::(?:open|create)")
    or
    path.regexpMatch("<std::fs(?:::\\w+)*::DirEntry(?: as [^>]+)?>::(?:metadata|file_type)")
  ) and
  result = "does blocking file I/O"
  or
  path.regexpMatch("<std::net(?:::\\w+)*::(?:TcpStream|TcpListener|UdpSocket)(?: as [^>]+)?>::.*") and
  not path.regexpMatch(".*::(?:local_addr|peer_addr|set_\\w+|take_error|try_clone|as_raw_fd|into_raw_fd|from_raw_fd|nodelay|ttl)") and
  result = "does blocking network I/O"
  or
  path.regexpMatch(".*\\bstd::net(?:::\\w+)*::ToSocketAddrs\\b.*::to_socket_addrs") and
  result = "does a blocking DNS lookup"
  or
  path.regexpMatch("<std::process(?:::\\w+)*::(?:Command|Child)(?: as [^>]+)?>::(?:output|status|wait|wait_with_output)") and
  result = "waits for a child process"
  or
  path.regexpMatch("<std::sync(?:::\\w+)*::Receiver(?:<[^>]*>)?(?: as [^>]+)?>::(?:recv|recv_timeout|iter)") and
  result = "blocks on a channel receive"
  or
  path.regexpMatch("<std::thread(?:::\\w+)*::JoinHandle(?:<[^>]*>)?(?: as [^>]+)?>::join") and
  result = "blocks until a thread finishes"
  or
  path.regexpMatch("<std::io(?:::\\w+)*::Stdin(?: as [^>]+)?>::(?:read_line|lines|read_to_string)") and
  result = "blocks reading standard input"
}

from Call call, Function target, string path, string reason
where
  target = call.getStaticTarget() and
  path = target.getCanonicalPath() and
  reason = blockingReason(path) and
  onAsyncRuntime(call) and
  not isTestCode(call)
select call,
  "This call to " + path + " " + reason +
    " on the async runtime. Use the tokio equivalent or tokio::task::spawn_blocking."
