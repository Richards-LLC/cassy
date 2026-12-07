// @vitest-environment jsdom
import { afterEach, expect, it } from "vitest";
import { applyTheme, parseSolvedTheme } from "./theme-apply";
import { ROLES } from "./theme-paint";

const roles = (hex: string) => Object.fromEntries(ROLES.map((role) => [role, hex]));
const solved = () => ({ solver: 1, name: "Forest night", light: roles("#E5E9EF"), dark: roles("#161A20"), radius: { container: 14, control: 8, tag: 4 }, shadow: "soft", motion: { pace: "standard", easing: "gentle", effects: [] } });

afterEach(() => document.documentElement.removeAttribute("style"));

it("applies the properties the app paints, and nothing from a value that is not a solved theme", () => {
  applyTheme(document.documentElement, parseSolvedTheme({ ...solved(), surface: { "type.scale": 1.2 } }));
  expect(document.documentElement.style.getPropertyValue("--radius-control")).toBe("8px");
  expect(document.documentElement.style.getPropertyValue("--type-scale")).toBe("1.2");

  const bad = (change: (theme: ReturnType<typeof solved>) => void) => { const theme = solved(); change(theme); return () => parseSolvedTheme(theme); };
  expect(bad((theme) => { theme.light.link = "red; background: url(x)"; })).toThrow();
  expect(bad((theme) => { theme.radius.tag = 4.5; })).toThrow();
  expect(bad((theme) => { theme.shadow = "glow"; })).toThrow();
});
