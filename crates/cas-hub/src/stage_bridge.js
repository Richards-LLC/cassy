(() => {
  "use strict";
  // In a tab of its own there is no stage to talk to.
  if (parent === self) return;
  const root = document.documentElement;
  // The page policy's frame-ancestors names one origin, so "*" reaches only
  // the Commander that minted this page's ticket.
  new ResizeObserver(() => {
    parent.postMessage({ stage: 1, type: "size", height: Math.ceil(root.getBoundingClientRect().height) }, "*");
  }).observe(root);
  addEventListener("message", event => {
    const data = event.data;
    if (event.source !== parent || !data || data.stage !== 1 || data.type !== "scheme") return;
    if (data.scheme === "light" || data.scheme === "dark") root.style.colorScheme = data.scheme;
  });
})();
