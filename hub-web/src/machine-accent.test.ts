import { describe, expect, it } from "vitest";
import { machineMonogram } from "./machine-accent";

describe("machine monogram", () => {
  it("takes the monogram from the first letter or digit", () => {
    expect(machineMonogram("Atlas · Linux")).toBe("A");
    expect(machineMonogram("  studio mac")).toBe("S");
    expect(machineMonogram("7th floor")).toBe("7");
    expect(machineMonogram("· ")).toBe("?");
  });
});
