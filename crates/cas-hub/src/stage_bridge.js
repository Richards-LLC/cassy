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
  // A live page (`/v1/pages/{ticket}/stage-live`) is served empty. It asks the
  // Commander that frames it for the reply's HTML once; the document it then
  // writes must not ask again.
  const live = /\/stage-live$/.test(location.pathname) && !self.stageLive;
  if (live) parent.postMessage({ stage: 1, type: "live" }, "*");
  addEventListener("message", event => {
    const data = event.data;
    if (event.source !== parent || !data || data.stage !== 1) return;
    if (live && data.type === "document" && typeof data.html === "string") {
      // The HTML replaces this document in the same opaque origin, under the
      // same response policy. Writing it drops this script's listeners, so the
      // bridge goes back in after the doctype, where the hub puts it in a page.
      const at = /^\s*(?:<!doctype[^>]*>)?/i.exec(data.html)[0].length;
      self.stageLive = true;
      document.open();
      document.write(data.html.slice(0, at) + "<script>" + bridge.textContent + "<" + "/script>" + data.html.slice(at));
      document.close();
      return;
    }
    if (data.type !== "scheme") return;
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
