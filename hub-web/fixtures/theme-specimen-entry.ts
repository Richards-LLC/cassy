import { VIEW_NAMES, type ViewName } from "./fixture-names";
import { renderFixtureView } from "./views";

const app = document.querySelector<HTMLDivElement>("#app");
if (!app) throw new Error("theme-specimen.html is missing #app");
// `?view=<fixture name>` shows any fixture under the page's look (the themeability probe walks them all).
const view = new URLSearchParams(window.location.search).get("view") ?? "theme-specimen";
if (VIEW_NAMES.includes(view as ViewName)) void renderFixtureView(app, view as ViewName);
else {
  app.textContent = `No fixture named ${view}`;
  document.documentElement.dataset.themeSpecimen = "unknown-view";
}
