(() => {
  "use strict";
  if (parent === self) return;
  const sceneUrl = new URL("scene", location.href);
  // Use the browser's origin, never Host or proxy headers. This second policy
  // intersects the response CSP before any untrusted document is created.
  const policy = document.createElement("meta");
  policy.httpEquiv = "Content-Security-Policy";
  policy.content = "frame-src " + sceneUrl.href;
  document.head.append(policy);
  const frame = document.createElement("iframe");
  frame.sandbox = "allow-scripts";
  frame.referrerPolicy = "no-referrer";
  frame.setAttribute("allow", "");
  frame.setAttribute("aria-hidden", "true");
  frame.tabIndex = -1;
  frame.title = "";
  let loaded = false, refused = false, endpoint;
  const transfer = () => {
    if (!loaded || refused || !endpoint) return;
    frame.contentWindow.postMessage({ scene: "hello", version: 1 }, "*", [endpoint]);
    endpoint = undefined;
  };
  addEventListener("securitypolicyviolation", event => {
    if (event.effectiveDirective !== "frame-src") return;
    refused = true;
    endpoint?.close();
    endpoint = undefined;
    frame.remove();
  });
  frame.addEventListener("load", () => {
    if (loaded) { refused = true; frame.remove(); return; }
    loaded = true;
    transfer();
  });
  addEventListener("message", function hello(event) {
    // The response's frame-ancestors admits only the ticket's controller
    // origin. No child, sibling or foreign window can be that parent.
    if (event.source !== parent || !event.data ||
        event.data.scene !== "hello" || event.data.version !== 1 ||
        Object.keys(event.data).length !== 2 || event.ports.length !== 1) return;
    removeEventListener("message", hello);
    if (refused) { event.ports[0].close(); return; }
    endpoint = event.ports[0];
    transfer();
  });
  frame.src = sceneUrl.href;
  document.body.append(frame);
})();
