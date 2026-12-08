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

export function sceneWrapperCsp(origin: string, scriptHash: string): string {
  const hash = scriptHash.replaceAll("-", "+").replaceAll("_", "/");
  const padded = hash.padEnd(Math.ceil(hash.length / 4) * 4, "=");
  return `sandbox allow-scripts allow-same-origin; default-src 'none'; script-src 'sha256-${padded}'; style-src 'unsafe-inline'; connect-src 'none'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors ${origin}`;
}
