export function spokenSupervisor(project: string | undefined, codename: string): string {
  return project ? `${project} supervisor` : codename;
}

export function supervisorDescription(project: string | undefined, codename: string, otherSession = false): string | undefined {
  if (!project) return undefined;
  return otherSession ? `earlier session ${codename}` : codename;
}

export function joinSpoken(parts: ReadonlyArray<string | undefined | null | false>): string {
  let spoken = "";
  for (const part of parts) {
    const text = (part || "").trim();
    if (!text) continue;
    if (!spoken) { spoken = text; continue; }
    spoken += /[.!?…:;,]$/.test(spoken) ? ` ${text}` : `, ${text}`;
  }
  return spoken;
}
