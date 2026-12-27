export const PHONE_MAX_WIDTH_REM = 53;
export const PHONE_MAX_SHORT_AXIS_REM = 30;
/** Media-query lengths resolve against the initial root font size, not html's. */
export const ROOT_FONT_PX = 16;

export const LANDSCAPE_PHONE_MEDIA_QUERY = `(max-height: ${PHONE_MAX_SHORT_AXIS_REM}rem) and (pointer: coarse)`;
export const PHONE_MEDIA_QUERY = `(max-width: ${PHONE_MAX_WIDTH_REM}rem), ${LANDSCAPE_PHONE_MEDIA_QUERY}`;

export interface ViewportEnvironment {
  readonly width: number;
  readonly height: number;
  readonly coarsePointer: boolean;
}

export function isPhoneLayout(environment: ViewportEnvironment): boolean {
  return environment.width <= PHONE_MAX_WIDTH_REM * ROOT_FONT_PX || isLandscapePhone(environment);
}

export function isLandscapePhone(environment: ViewportEnvironment): boolean {
  return environment.coarsePointer && environment.height <= PHONE_MAX_SHORT_AXIS_REM * ROOT_FONT_PX;
}
