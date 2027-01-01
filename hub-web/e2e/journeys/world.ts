import type { Machine } from "./hub-double";

export const ATLAS: Machine = {
  id: "atlas",
  label: "Atlas · Linux",
  sessions: [{ database_id: "0123456789abcdef0123456789abcdef", name: "patient-pelican-9", supervisor: "patient-pelican-9", project_dir: "/projects/cas-src", workers: ["young-otter-14"], liveness: "live", ws_port: 48100, machine_online: true }],
};

export const STUDIO: Machine = {
  id: "studio",
  label: "Studio Mac · macOS",
  sessions: [{ database_id: "abcdef0123456789abcdef0123456789", name: "calm-otter-4", supervisor: "calm-otter-4", project_dir: "/projects/gabber-studio", workers: ["bright-robin-85"], liveness: "live" }],
};

export const PELICAN = "patient-pelican-9";
export const OTTER = "calm-otter-4";
