import type { LibraryEntry, SolvedTheme } from "../../src/theme";

export const TEAM_THEMES: LibraryEntry[] = [
  {"name": "Rose after hours", "description": "Rose after hours: a dusty-rose night theme with two slow waves drifting along the foot of the page, and see-through side, header and composer panels.", "palette": {"light": ["#EFE6EC", "#FFF7FC", "#241E22", "#C2416B", "#B1315D"], "dark": ["#1E181C", "#2F282D", "#F2E9EF", "#CF4D75", "#F36E94"]}},
  {"name": "Cherry Blossom", "description": "Rose-pink petals drift down on two crosswinds.", "palette": {"light": ["#F2E2E9", "#FFF5F9", "#261B20", "#C24C83", "#A9346D"], "dark": ["#21161B", "#32272C", "#F7E7EE", "#C75187", "#EB71A7"]}},
  {"name": "First Snow", "description": "Fine flurries and softly lit flakes fall across a winter-blue sky.", "palette": {"light": ["#DAEBFF", "#F6FAFF", "#142130", "#5578A6", "#416491"], "dark": ["#172434", "#212F3F", "#FFFFFF", "#A6CDFF", "#A6CDFF"]}},
  {"name": "Low Tide", "description": "A sea-green swell moves below two fine lines of foam.", "palette": {"light": ["#E0EFE9", "#F4FFFA", "#192420", "#188578", "#007166"], "dark": ["#111C18", "#222E29", "#E2F1EB", "#278E81", "#4DAEA0"]}},
  {"name": "Northern Lights", "description": "Teal and violet ribbons sway across a deep blue sky.", "palette": {"light": ["#D8EBFF", "#F6FAFF", "#0F2132", "#00866E", "#00705C"], "dark": ["#122536", "#1C2F41", "#FFFFFF", "#51CDAF", "#51CDAF"]}},
  {"name": "Paper Lanterns", "description": "Peach lanterns rise and sway against a plum dusk.", "palette": {"light": ["#F7E2F0", "#FFF7FD", "#291A25", "#B85B54", "#A04640"], "dark": ["#2D1E29", "#372833", "#FFFEFF", "#E8867D", "#F08D84"]}},
  {"name": "Perseid Watch", "description": "Violet stars drift past with a brief meteor every 23 seconds.", "palette": {"light": ["#E5E6FF", "#F9F9FF", "#1D1C35", "#7B6ABD", "#6755A5"], "dark": ["#1A1932", "#2B2A45", "#EEEFFF", "#A595EB", "#A595EB"]}},
  {"name": "Signal Board", "description": "Small green signals travel across etched circuit traces.", "palette": {"light": ["#D6EFEA", "#EBFFFA", "#0F2420", "#0A8754", "#007246"], "dark": ["#122723", "#1C312D", "#FFFFFF", "#70D79F", "#70D79F"]}},
  {"name": "Window Rain", "description": "Two layers of blue-gray rain slide down the glass.", "palette": {"light": ["#E1E8FF", "#F8FAFF", "#191F31", "#6074B1", "#4D609B"], "dark": ["#1D2336", "#272D41", "#FFFFFF", "#899FDF", "#8FA6E6"]}},
];

export const ROSE: SolvedTheme = {
  "solver": 1,
  "name": "Rose after hours",
  "light": {
    "canvas": "#EFE6EC",
    "mark": "#E5DCE2",
    "surface": "#FFF7FC",
    "sunken": "#E8DFE5",
    "line": "#D6CED3",
    "edge": "#7C757A",
    "ink": "#241E22",
    "ink2": "#595257",
    "off": "#776F74",
    "action": "#C2416B",
    "on-action": "#FFFFFF",
    "link": "#B1315D",
    "select": "#F9D6DD",
    "you": "#F9D6DD",
    "on-you": "#241E22"
  },
  "dark": {
    "canvas": "#1E181C",
    "mark": "#251E23",
    "surface": "#2F282D",
    "sunken": "#161014",
    "line": "#413A3F",
    "edge": "#9C949A",
    "ink": "#F2E9EF",
    "ink2": "#B9B0B6",
    "off": "#A49CA1",
    "action": "#CF4D75",
    "on-action": "#29000E",
    "link": "#F36E94",
    "select": "#522431",
    "you": "#522431",
    "on-you": "#F2E9EF"
  },
  "radius": {
    "container": 16,
    "control": 10,
    "tag": 6
  },
  "shadow": "soft",
  "motion": {
    "pace": "standard",
    "easing": "gentle",
    "effects": [
      "crossfade"
    ]
  },
  "css": ".conversation-shell::before, .conversation-shell::after {\n  content: \"\"; position: fixed; z-index: -1; left: 0; bottom: 0;\n  width: 200%; height: 44%; pointer-events: none;\n  background: var(--bg-active);\n  mask: url(\"data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 1200 200' preserveAspectRatio='none'%3E%3Cpath d='M0 80C200 0 400 0 600 80S1000 160 1200 80V200H0Z'/%3E%3C/svg%3E\") repeat-x bottom / 50% 100%;\n  opacity: 0.55;\n  animation: rose-drift 60s linear infinite;\n}\n.conversation-shell::after { height: 30%; opacity: 0.4; animation-duration: 90s; animation-direction: reverse; }\n@keyframes rose-drift { to { transform: translateX(-50%); } }\n.conversation-context, .conversation-context > *, .conversation-heading, .conversation-composer { background: color-mix(in oklab, var(--bg-panel) 55%, transparent) !important; }"
};
