## Primary Journeys

Run `cas integrate agent-browser init` from a Cassy project to install agent-browser and Chrome for Testing under `.cas/agent-browser/`. Setup requires Node.js 22 or later and npm. Repeating setup preserves existing policy and settings.

`cas integrate agent-browser verify` and `cas doctor` report the installed CLI and Chrome executable along with the configured domains, actions, and page output limit. Edit `.cas/agent-browser/settings.json` to add permitted hostnames or `*.example.com` patterns to `allowedDomains` and adjust `maxOutput` from 1 to 32,000 characters. The defaults permit localhost and 127.0.0.1 and limit page output to 4,000 characters. On hosts that require a system Chrome sandbox profile, set `chromeExecutable` to the absolute path of an installed Chrome executable.

Use `cas integrate agent-browser run open <http-or-https-url>`, `run snapshot -i`, `run click @e1`, and `run close` to drive the project's headless session. The default `.cas/agent-browser/policy.json` permits those operations and denies other upstream actions. Projects can narrow the policy and must keep `close` available.
