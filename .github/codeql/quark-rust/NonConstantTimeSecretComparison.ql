/**
 * @name Secret compared in non-constant time
 * @description Comparing a password, token, MAC or signature with `==` or `!=` returns as soon
 *              as the first byte differs, so the response time tells an attacker how much of
 *              a guess was right. Compare with `subtle::ConstantTimeEq::ct_eq` instead, as the
 *              rest of Quark does.
 * @kind problem
 * @problem.severity error
 * @security-severity 7.4
 * @precision medium
 * @id quark/rust/non-constant-time-secret-comparison
 * @tags security
 *       external/cwe/cwe-208
 */

import rust
import codeql.concepts.internal.SensitiveDataHeuristics

/** A name that, on its own, says the value is secret. */
bindingset[name]
predicate secretName(string name) {
  (
    name.regexpMatch("(?i)(?:.*_)?(?:token|secret|password|passwd|hmac|mac|signature|proof|credential)s?(?:_.*)?")
    or
    // The shared heuristics CodeQL uses for passwords, API keys and secrets.
    HeuristicNames::nameIndicatesSensitiveData(name,
      [SensitiveDataClassification::password(), SensitiveDataClassification::secret()])
  ) and
  // Settings about a secret (min_password, max_token_age) are not secrets.
  not name.regexpMatch("(?i)(?:min|max|allow|require|need)_.*") and
  // Names that talk about a secret rather than hold one.
  not name.regexpMatch("(?i).*(?:_len|_count|_kind|_type|_name|_id|_at|_path|_file|_ttl|_expiry|_expires|_enabled)$")
}

/** Gets the expression that `e` reads its bytes from, looking through borrows and views. */
Expr underlying(Expr e) {
  result = e
  or
  result = underlying(e.(RefExpr).getExpr())
  or
  result = underlying(e.(PrefixExpr).getExpr())
  or
  exists(MethodCallExpr m | m = e |
    m.getIdentifier().getText() =
      ["as_bytes", "as_str", "as_ref", "as_slice", "trim", "to_vec", "to_string", "to_owned",
       "clone", "deref", "finalize"] and
    result = underlying(m.getReceiver())
  )
}

/** Holds if `e` evaluates to a secret. */
predicate isSecret(Expr e) {
  exists(Expr u | u = underlying(e) |
    secretName(u.(VariableAccess).getVariable().getText())
    or
    secretName(u.(FieldExpr).getIdentifier().getText())
    or
    secretName(u.(MethodCallExpr).getIdentifier().getText())
    or
    secretName(u.(Call).getStaticTarget().(Function).getName().getText())
  )
}

/** Holds if `e` is a value whose contents are public, so comparing with it leaks nothing. */
predicate isPublicConstant(Expr e) {
  underlying(e) instanceof LiteralExpr
  or
  // `Option::None`, an enum variant, a constant
  underlying(e).(PathExpr).getPath().getText().regexpMatch("None|[A-Z][A-Z0-9_]*|.*::[A-Z]\\w*")
}

/** Holds if `n` is test code: a `mod tests` block, a `tests/` directory or the test harness. */
predicate isTestCode(AstNode n) {
  exists(Module m | m.getName().getText() = "tests" | n.getParentNode+() = m)
  or
  n.getLocation().getFile().getRelativePath().regexpMatch("(?:.*/)?tests/.*|crates/testkit/.*")
}

from BinaryExpr cmp, Expr secret
where
  cmp.getOperatorName() = ["==", "!="] and
  secret = cmp.getAnOperand() and
  isSecret(secret) and
  not isPublicConstant(cmp.getAnOperand()) and
  not isTestCode(cmp)
select cmp,
  "This comparison of the secret $@ stops at the first differing byte, which leaks timing. Use subtle::ConstantTimeEq::ct_eq.",
  secret, secret.toString()
