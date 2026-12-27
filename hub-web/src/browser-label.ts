export function browserLabel(userAgent: string): string {
  const browser = /Edg(e|A|iOS)?\//.test(userAgent) ? "Edge"
    : /Firefox\/|FxiOS\//.test(userAgent) ? "Firefox"
      : /Chrome\/|CriOS\//.test(userAgent) ? "Chrome"
        : /Safari\//.test(userAgent) ? "Safari"
          : "Browser";
  const device = /iPhone/.test(userAgent) ? "iPhone"
    : /iPad/.test(userAgent) ? "iPad"
      : /Android/.test(userAgent) ? "Android"
        : /Mac OS X|Macintosh/.test(userAgent) ? "Mac"
          : /Windows/.test(userAgent) ? "Windows"
            : /CrOS/.test(userAgent) ? "ChromeOS"
              : /Linux/.test(userAgent) ? "Linux"
                : "this device";
  return `${browser} on ${device}`;
}
