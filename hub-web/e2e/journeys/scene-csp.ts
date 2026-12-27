/**
 * The policy a theme's scene is served under. Mirrors `scene_csp` in
 * crates/cas-hub/src/visual_pages.rs, which pins the same string.
 */
export const sceneCsp = (frameAncestor: string) => `sandbox allow-scripts; script-src 'unsafe-inline'; default-src 'none'; worker-src blob:; img-src data:; media-src data:; style-src 'unsafe-inline'; font-src data:; base-uri 'none'; form-action 'none'; frame-ancestors ${frameAncestor}`;

export function sceneWrapperCsp(origin: string, scriptHash: string): string {
  const hash = scriptHash.replaceAll("-", "+").replaceAll("_", "/");
  const padded = hash.padEnd(Math.ceil(hash.length / 4) * 4, "=");
  return `sandbox allow-scripts allow-same-origin; default-src 'none'; script-src 'sha256-${padded}'; style-src 'unsafe-inline'; connect-src 'none'; frame-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors ${origin}`;
}
