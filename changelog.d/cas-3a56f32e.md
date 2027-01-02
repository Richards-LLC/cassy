### Added — Commander

- **OpenCode profile and validated model selection** — Was: launching OpenCode
  from Commander could probe the default profile instead of a named profile or
  offer a configured local alias that startup refused. Now: Commander discovers
  named OpenCode profiles independently, confirms configured aliases against the
  effective server and CLI listing before advertising them, and isolates each
  profile's settings on launch.
