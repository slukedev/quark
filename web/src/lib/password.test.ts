import { describe, expect, it } from "vitest";
import { passwordProblem } from "./password";

describe("new passwords", () => {
  it("take any length but empty when there's no minimum", () => {
    expect(passwordProblem("", null)).toBe("Enter a password.");
    expect(passwordProblem("x", null)).toBeNull();
    expect(passwordProblem("x", undefined)).toBeNull();
  });

  it("need the minimum when one is set, counted in characters", () => {
    expect(passwordProblem("", 8)).toBe("Enter a password.");
    expect(passwordProblem("seven77", 8)).toBe("Use at least 8 characters.");
    expect(passwordProblem("eight888", 8)).toBeNull();
    // Five characters, ten UTF-16 units: short of six, as the server counts.
    expect(passwordProblem("😀😀😀😀😀", 6)).toBe("Use at least 6 characters.");
    expect(passwordProblem("😀😀😀😀😀", 5)).toBeNull();
  });
});
