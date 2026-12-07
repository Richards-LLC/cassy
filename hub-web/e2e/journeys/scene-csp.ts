/**
 * The policy a theme's scene is served under: the visual-reply page policy
 * (cas-cli/src/hub/visual_page_csp.txt) plus inline script, and without the
 * hub's own origin as a source. Mirrors `scene_csp` in
 * cas-cli/src/hub/visual_pages.rs, which pins the same string.
 */
export const sceneCsp = (pagePolicy: string, frameAncestor: string) => pagePolicy
  .replace("sandbox;", "sandbox allow-scripts; script-src 'unsafe-inline';")
  .replaceAll(" 'self'", "")
  .replace("{frame_ancestor}", frameAncestor);
