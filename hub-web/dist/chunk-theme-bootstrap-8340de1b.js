(() => {
  const root = document.documentElement;
  let scheme, colourway, custom;
  try {
    scheme = localStorage.getItem("commander.scheme");
    colourway = localStorage.getItem("commander.colourway");
    custom = localStorage.getItem("commander.theme");
  } catch {
    return;
  }

  // An agent theme's boot cache. This file is copied verbatim, so it repeats
  // theme-paint.ts's allow-list; theme.test.ts runs both on the same inputs.
  const bezier = "\\d(?:\\.\\d+)?";
  const family = "(?:\"[A-Za-z][A-Za-z0-9 .'-]{0,39}\"|[a-z][a-z-]{2,20})";
  const rules = [
    [/^--(?:light|dark)-(?:canvas|mark|surface|sunken|line|edge|ink|ink2|off|action|on-action|link|select|you|on-you)$/, /^#[0-9a-f]{6}$/i],
    [/^--radius-(?:container|control|tag)$/, /^\d{1,2}px$/],
    [/^--shadow-overlay$/, /^(?:none|0 \d{1,2}px \d{1,2}px rgb\(20 16 10 \/ 0\.\d{1,2}\))$/],
    [/^--overlay-backdrop$/, /^rgb\(20 16 10 \/ 0\.\d{1,2}\)$/],
    [/^--theme-motion-(?:chrome|reveal)$/, /^\d{1,3}ms$/],
    [/^--theme-motion-easing$/, new RegExp(`^cubic-bezier\\(${bezier}, ${bezier}, ${bezier}, ${bezier}\\)$`)],
    [/^--(?:radius-pill|line-width|state-rule-width|focus-ring-width)$/, /^\d{1,3}px$/],
    [/^--(?:type-scale|line-ui|density|icon-weight)$/, /^\d(?:\.\d{1,3})?$/],
    [/^--tracking-label$/, /^-?\d(?:\.\d{1,3})?em$/],
    [/^--weight-(?:regular|medium|semibold)$/, /^[1-9]00$/],
    [/^--line-style$/, /^(?:solid|dashed|dotted|double)$/],
    [/^--shadow-(?:raised|control)$/, /^var\(--shadow-(?:raised|control)-(?:none|soft|standard|firm|hard)\)$/],
    [/^--font-(?:ui|mono|display)$/, new RegExp(`^${family}(?:, ${family}){0,5}, var\\(--font-(?:ui|ui-base|mono-base)\\)$`)],
  ];
  let properties;
  try {
    const map = JSON.parse(custom);
    const kept = Object.entries(map).filter(([name, value]) => typeof value === "string" && rules.some(([names, values]) => names.test(name) && values.test(value)));
    if (kept.filter(([name]) => /^--(?:light|dark)-/.test(name)).length === 30) properties = kept;
  } catch {}
  if (properties) {
    let style = root.style;
    try {
      const sheet = new CSSStyleSheet();
      sheet.insertRule('html[data-theme="custom"] {}');
      document.adoptedStyleSheets = [...document.adoptedStyleSheets, sheet];
      style = sheet.cssRules[0].style;
    } catch {}
    for (const [name, value] of properties) style.setProperty(name, value);
    root.dataset.theme = "custom";
  } else if (colourway) root.dataset.colourway = colourway;
  if (scheme !== "light" && scheme !== "dark") return;

  root.dataset.scheme = scheme;
  document.querySelector('meta[name="color-scheme"]').content = scheme;
  const schemeMeta = document.querySelector(`meta[name="theme-color"][media="(prefers-color-scheme: ${scheme})"]`);
  const override = schemeMeta.cloneNode();
  override.removeAttribute("media");
  override.id = "theme-color-override";
  document.querySelector('meta[name="theme-color"]').before(override);
})();
