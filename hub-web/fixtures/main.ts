import "../src/styles.css";
import { VIEW_NAMES, type ViewName } from "./fixture-names";
import { renderFixtureView } from "./views";

const fixtureParam = new URLSearchParams(window.location.search).get("fixture") ?? "conversations-list";
const fixtureName: ViewName = VIEW_NAMES.includes(fixtureParam as ViewName)
  ? fixtureParam as ViewName
  : "conversations-list";

const appRoot = document.querySelector<HTMLDivElement>("#app");
if (!appRoot) throw new Error("Fixture shell is missing #app");
const app: HTMLDivElement = appRoot;

/** The strict gate's self-test: ?broken=1 plants one deliberate contrast defect on the default fixture. */
function plantBrokenContrast(): void {
  const style = document.createElement("style");
  style.textContent = ".fixture-broken-contrast { color: var(--bg-panel); background: var(--bg-panel); }";
  document.head.append(style);
  const defect = document.createElement("p");
  defect.className = "fixture-broken-contrast";
  defect.textContent = "Deliberate contrast defect";
  document.querySelector("main")?.append(defect);
}

void renderFixtureView(app, fixtureName).then(() => {
  if (fixtureName === "conversations-list" && new URLSearchParams(window.location.search).has("broken")) plantBrokenContrast();
});
