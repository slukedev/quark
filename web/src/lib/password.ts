/**
 * What's wrong with a new password, as the server would say it, or null. `min`: the domain's
 * minimum length (the `minPassword` setting) when it's on; otherwise any password but an empty
 * one. Length counts characters, as the server does, not UTF-16 units.
 */
export function passwordProblem(password: string, min: number | null | undefined): string | null {
  if (!password) return "Enter a password.";
  if (min && [...password].length < min) return `Use at least ${min} characters.`;
  return null;
}
