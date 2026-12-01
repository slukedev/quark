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

/** Holds if `n` is inside a `mod tests` block, where blocking setup is harmless. */
predicate inTestModule(AstNode n) {
  exists(Module m | m.getName().getText() = "tests" | n.getParentNode+() = m)
}

/** Gets a description of why the function at canonical path `path` blocks. */
bindingset[path]
string blockingReason(string path) {
  path.regexpMatch("(?:<)?std::thread::sleep(?:>)?.*") and result = "sleeps the thread"
  or
  path.regexpMatch(".*\\bstd::fs::.*") and result = "does blocking file I/O"
  or
  path.regexpMatch(".*\\bstd::net::(?:TcpStream|TcpListener|UdpSocket)\\b.*") and
  result = "does blocking network I/O"
  or
  path.regexpMatch(".*\\bstd::net::(?:ToSocketAddrs|addr)\\b.*to_socket_addrs.*") and
  result = "does a blocking DNS lookup"
  or
  path.regexpMatch(".*\\bstd::process::(?:Command|Child)\\b.*::(?:output|status|wait|wait_with_output)") and
  result = "waits for a child process"
  or
  path.regexpMatch(".*\\bstd::sync::mpsc::Receiver\\b.*::recv(?:_timeout)?") and
  result = "blocks on a channel receive"
  or
  path.regexpMatch(".*\\bstd::thread::JoinHandle\\b.*::join") and
  result = "blocks until a thread finishes"
  or
  path.regexpMatch(".*\\bstd::io::(?:stdin|Stdin\\b.*::read_line)") and
  result = "blocks reading standard input"
}

from Call call, Function target, string path, string reason
where
  target = call.getStaticTarget() and
  path = target.getCanonicalPath() and
  reason = blockingReason(path) and
  onAsyncRuntime(call) and
  not inTestModule(call)
select call,
  "This call to " + path + " " + reason +
    " on the async runtime. Use the tokio equivalent or tokio::task::spawn_blocking."
