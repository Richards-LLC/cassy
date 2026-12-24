(() => {
  "use strict";
  // In a tab of its own there is no stage to talk to.
  if (parent === self) return;
  const root = document.documentElement;
  const bridge = document.currentScript;
  // The page policy's frame-ancestors names one origin, so "*" reaches only
  // the Commander that minted this page's ticket.
  new ResizeObserver(() => {
    parent.postMessage({ stage: 1, type: "size", height: Math.ceil(root.getBoundingClientRect().height) }, "*");
  }).observe(root);
  addEventListener("message", event => {
    const data = event.data;
    if (event.source !== parent || !data || data.stage !== 1 || data.type !== "scheme") return;
    const scheme = data.scheme;
    if (scheme !== "light" && scheme !== "dark") return;
    // A page the hub served for one scheme carries the hub's own rule next to
    // this script and has that scheme written into its media queries. Only
    // the hub can serve it for the other, so ask it to.
    const rule = bridge.nextElementSibling;
    const served = rule && rule.localName === "style" && /^@media screen\{html:root\{color-scheme:(light|dark)!important\}\}$/.exec(rule.textContent);
    if (served) {
      if (served[1] === scheme) return;
      const url = new URL(location.href);
      url.searchParams.set("theme", scheme);
      location.replace(url);
      return;
    }
    // !important, so the page's own stylesheet cannot hold the old scheme.
    root.style.setProperty("color-scheme", scheme, "important");
  });
})();
