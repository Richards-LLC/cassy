export interface Box { left: number; right: number; top: number; bottom: number; width: number; height: number }

export function toastTopClearOfBanner(toastTop: number, toast: Box, banner: Box | undefined, gap = 8): number | undefined {
  if (!banner || banner.width === 0 || banner.bottom <= 0 || !Number.isFinite(toastTop)) return undefined;
  const overlapsX = toast.width === 0 || (toast.left < banner.right && toast.right > banner.left);
  const overlapsY = toastTop < banner.bottom && toastTop + Math.max(toast.height, 1) > banner.top;
  return overlapsX && overlapsY ? Math.ceil(banner.bottom + gap) : undefined;
}

export function toastPlacementInThread(header: Box | undefined, column: Box | undefined, viewportWidth: number, gap = 8): { top: number; right: number } | undefined {
  if (!header || !column || header.width === 0 || column.width === 0) return undefined;
  if (column.left <= 0 && column.right >= viewportWidth) return undefined;
  return { top: Math.ceil(header.bottom + gap), right: Math.max(gap, Math.floor(viewportWidth - column.right + gap)) };
}

export function toastTopAboveAction(toast: Box, action: Box | undefined, clearOf: Box | undefined, gap = 8): number | undefined {
  if (!action || action.width === 0 || action.top <= 0) return undefined;
  const top = Math.floor(action.top - gap - Math.max(toast.height, 1));
  if (clearOf && top < clearOf.bottom + gap) return undefined;
  return top;
}
