import { appendEmojiText } from "./emoji-text";
/**
 * The deliberately small Markdown dialect accepted in supervisor replies.
 *
 * The renderer builds every node itself. Body text is never assigned to
 * innerHTML, which keeps tags, entities, and unsupported link schemes literal.
 */
import { createCodeFrame } from "./code-frame";
import {
  bareFilePathAt, filePlaceholder, fileReference, imagePlaceholder, imageReference,
  isLocalFilePath, localFileUrlPath, pairReplyImages,
} from "./reply-images";
import { URL_PATTERN } from "./terminal-links";
import { replyLinkElement } from "./reply-links";

interface ListMarker {
  indent: number;
  ordered: boolean;
  content: string;
}

const FENCE = /^ {0,3}(`{3,}|~{3,})(.*)$/;
const REPLY_HEADING_OFFSET = 2;
const HEADING = /^\s{0,3}#{1,6}(?:\s+|$)(.*)$/;
const CALLOUT = /^\s{0,3}>[ \t]?\[!(NOTE|WARNING|CAUTION)\][ \t]*$/i;
const QUOTE_LINE = /^\s{0,3}>[ \t]?/;
/** Quotes nested deeper than this stay literal text. */
const QUOTE_DEPTH = 8;
const RULE = /^ {0,3}([-*_])[ \t]*(?:\1[ \t]*){2,}$/;
const TASK = /^\[([ xX])\][ \t]+/;
const LIST = /^(\s*)([-+*]|\d+[.)])\s+(.*)$/;
const LEGACY_NUMBER = /(?:\(\d+\)|\d+\))(?=[ \t]+)/g;
const ALL_CAPS_LABEL = "[A-Z][A-Z0-9]*(?:[ \\t]+[A-Z][A-Z0-9]*)*";
const LEAD = new RegExp(`^(?:Status\\s+\\d{1,2}:[\\dx]{2}Z\\.(?:[ \\t]+${ALL_CAPS_LABEL}:)?|[^.\\n]{1,120}\\.[ \\t]+${ALL_CAPS_LABEL}:)`);
const INLINE_MARKDOWN = /`[^`\n]+`|\*\*[^*\n]+\*\*|\*[^*\n]+\*|~~[^~\n]+~~|!?\[[^\]\n]*\]\([^\n)]+\)/;

function listMarker(line: string): ListMarker | undefined {
  const match = RULE.test(line) ? null : LIST.exec(line);
  if (!match) return undefined;
  return { indent: match[1]!.replace(/\t/g, "  ").length, ordered: /^\d/.test(match[2]!), content: match[3]! };
}

function isFence(line: string): boolean {
  const match = FENCE.exec(line);
  return match !== null && !(match[1]![0] === "`" && match[2]!.includes("`"));
}

function closesFence(line: string, opening: string): boolean {
  const match = FENCE.exec(line);
  return match !== null && match[1]![0] === opening[0] && match[1]!.length >= opening.length && !match[2]!.trim();
}

function isBlockStart(line: string): boolean {
  return isFence(line) || HEADING.test(line) || QUOTE_LINE.test(line) || RULE.test(line) || listMarker(line) !== undefined;
}

/** Whether rendering gives this message structure beyond inline text and paragraphs. */
export function hasBlockMarkdown(source: string): boolean {
  return source.split(/\r\n?|\n/).some(isBlockStart);
}

function leadingPlainText(source: string): string | undefined {
  const match = LEAD.exec(source);
  return match && match[0] ? match[0] : undefined;
}

function hasMarkdownMarkers(source: string): boolean {
  if (INLINE_MARKDOWN.test(source)) return true;
  return source.split("\n").some((line) => {
    if (isFence(line) || HEADING.test(line) || QUOTE_LINE.test(line) || RULE.test(line)) return true;
    const marker = listMarker(line);
    // A closing parenthesis is the legacy prose form handled below. A dot or
    // a bullet at line start remains the Markdown contract.
    return marker !== undefined && !/^\s*\d+\)\s+/.test(line);
  });
}

interface LegacyEnumeration {
  prefix: string;
  items: string[];
}

function legacyEnumeration(source: string): LegacyEnumeration | undefined {
  const markers: Array<{ index: number; end: number; number: number }> = [];
  for (const match of source.matchAll(LEGACY_NUMBER)) {
    const index = match.index ?? -1;
    if (index < 0 || (index > 0 && !/\s/.test(source[index - 1]!))) continue;
    markers.push({ index, end: index + match[0].length, number: Number.parseInt(match[0].replace(/[()]/g, ""), 10) });
  }
  if (markers.length < 2 || markers[0]!.number !== 1) return undefined;

  const prefix = source.slice(0, markers[0]!.index).trim();
  for (let index = 1; index < markers.length; index += 1) {
    if (markers[index]!.number !== markers[index - 1]!.number + 1) return undefined;
  }

  const items = markers.map((marker, index) => source.slice(marker.end, markers[index + 1]?.index ?? source.length).trim());
  if (items.some((item) => !item)) return undefined;
  return { prefix, items };
}

/**
 * Older supervisors sometimes put numbered prose in one line instead of
 * emitting Markdown. A recognized lead becomes a bold first paragraph; when
 * the lead is not recognizable, keep it as a plain paragraph before the list.
 */
function normalizePlainText(source: string): string {
  if (hasMarkdownMarkers(source)) return source;
  const enumeration = legacyEnumeration(source);
  if (enumeration) {
    const parts: string[] = [];
    if (enumeration.prefix) {
      parts.push(leadingPlainText(enumeration.prefix) === enumeration.prefix ? `# ${enumeration.prefix}` : enumeration.prefix);
    }
    parts.push(enumeration.items.map((item, index) => `${index + 1}. ${item}`).join("\n"));
    return parts.join("\n\n");
  }

  const lead = leadingPlainText(source);
  if (!lead) return source;
  return `# ${lead}${source.slice(lead.length)}`;
}

const BARE_URL = new RegExp(URL_PATTERN.source, "y");

/** Only https URLs become navigation anchors. */
function isSafeLinkUrl(url: string): boolean {
  return /^https:\/\//i.test(url) && !/[\s<>]/.test(url);
}

function unwrapLinkTarget(target: string): string {
  return target.startsWith("<") && target.endsWith(">") ? target.slice(1, -1) : target;
}

function inlineCode(document: Document, text: string): HTMLElement {
  const code = document.createElement("code");
  code.className = "markdown-inline-code";
  code.textContent = text;
  return code;
}

function linkElement(document: Document, url: string): HTMLAnchorElement {
  const link = document.createElement("a");
  link.className = "markdown-link";
  link.href = url;
  link.target = "_blank";
  link.rel = "noopener";
  return link;
}

/** A bare URL at `index`, without trailing sentence punctuation or an unbalanced ')'. */
function bareUrlAt(source: string, index: number): string | undefined {
  if (index > 0 && /[\w/]/.test(source[index - 1]!)) return undefined;
  BARE_URL.lastIndex = index;
  let url = BARE_URL.exec(source)?.[0];
  while (url) {
    const trimmed = url.replace(/[.,;:!?*]+$/, "");
    if (trimmed !== url) { url = trimmed; continue; }
    if (url.endsWith(")") && url.split(")").length > url.split("(").length) { url = url.slice(0, -1); continue; }
    break;
  }
  return url && isSafeLinkUrl(url) && url.length > "https://".length ? url : undefined;
}

/** Where the `~~struck~~` text opened at `index` ends; tildes beside a space are not markers. */
function strikeEnd(source: string, index: number): number | undefined {
  const close = source.indexOf("~~", index + 2);
  return close > index + 2 && !/^\s|\s$/.test(source.slice(index + 2, close)) ? close : undefined;
}

export function appendInline(document: Document, parent: HTMLElement, source: string): void {
  let index = 0;
  let plainStart = 0;
  const flush = (end: number): void => {
    if (end > plainStart) appendEmojiText(document, parent, source.slice(plainStart, end));
  };
  const nested = (element: HTMLElement, text: string): void => appendInline(document, element, text);

  while (index < source.length) {
    if (source[index] === "`") {
      const close = source.indexOf("`", index + 1);
      if (close > index + 1) {
        flush(index);
        const path = source.slice(index + 1, close);
        const code = inlineCode(document, path);
        parent.append(filePlaceholder(document, path, code) ?? code);
        index = close + 1;
        plainStart = index;
        continue;
      }
    }

    // An image is an artifact or file the machine re-proves, or an https
    // address; every other image URL stays literal text.
    if (source[index] === "!" && source[index + 1] === "[") {
      const labelEnd = source.indexOf("](", index + 2);
      const urlEnd = labelEnd < 0 ? -1 : source.indexOf(")", labelEnd + 2);
      if (labelEnd >= index + 2 && urlEnd > labelEnd + 2) {
        const text = source.slice(index, urlEnd + 1);
        const reference = imageReference(source.slice(labelEnd + 2, urlEnd));
        flush(index);
        parent.append(reference ? imagePlaceholder(document, source.slice(index + 2, labelEnd).trim(), reference, text, fileReference(source.slice(labelEnd + 2, urlEnd))) : document.createTextNode(text));
        index = urlEnd + 1;
        plainStart = index;
        continue;
      }
    }

    if (source[index] === "[") {
      const labelEnd = source.indexOf("](", index + 1);
      const urlEnd = labelEnd < 0 ? -1 : source.indexOf(")", labelEnd + 2);
      if (labelEnd > index + 1 && urlEnd >= labelEnd + 2) {
        const label = source.slice(index + 1, labelEnd);
        const url = source.slice(labelEnd + 2, urlEnd);
        flush(index);
        const cassyLink = replyLinkElement(document, label, url);
        if (cassyLink) {
          parent.append(cassyLink);
        } else if (isSafeLinkUrl(url)) {
          const link = linkElement(document, url);
          nested(link, label);
          parent.append(link);
        } else {
          const literal = document.createTextNode(source.slice(index, urlEnd + 1));
          const target = unwrapLinkTarget(url);
          const path = localFileUrlPath(target) ?? target.replace(/#L\d+(?:-L?\d+)?$/i, "");
          if (isLocalFilePath(path)) {
            const code = inlineCode(document, label);
            code.title = path;
            // A refused bare path without a line anchor keeps its original markup.
            const fallback = target === path ? literal : code;
            parent.append(filePlaceholder(document, path, fallback) ?? code);
          } else {
            parent.append(literal);
          }
        }
        index = urlEnd + 1;
        plainStart = index;
        continue;
      }
    }

    const path = source[index] === "/" ? bareFilePathAt(source, index) : undefined;
    if (path) {
      flush(index);
      parent.append(filePlaceholder(document, path, document.createTextNode(path))!);
      index += path.length;
      plainStart = index;
      continue;
    }

    const bare = source[index] === "h" ? bareUrlAt(source, index) : undefined;
    if (bare) {
      flush(index);
      const link = linkElement(document, bare);
      link.textContent = bare;
      parent.append(link);
      index += bare.length;
      plainStart = index;
      continue;
    }

    const strong = source.startsWith("**", index);
    if (strong) {
      const close = source.indexOf("**", index + 2);
      if (close > index + 2) {
        flush(index);
        const bold = document.createElement("strong");
        nested(bold, source.slice(index + 2, close));
        parent.append(bold);
        index = close + 2;
        plainStart = index;
        continue;
      }
    }

    if (source.startsWith("~~", index)) {
      const close = strikeEnd(source, index);
      if (close) {
        flush(index);
        const struck = document.createElement("del");
        nested(struck, source.slice(index + 2, close));
        parent.append(struck);
        index = close + 2;
        plainStart = index;
        continue;
      }
    }

    if (source[index] === "*") {
      if (source[index + 1] !== "*") {
        const close = source.indexOf("*", index + 1);
        if (close > index + 1) {
          flush(index);
          const italic = document.createElement("em");
          nested(italic, source.slice(index + 1, close));
          parent.append(italic);
          index = close + 1;
          plainStart = index;
          continue;
        }
      }
    }
    index += 1;
  }
  flush(source.length);
}

function inlinePlainText(source: string): string {
  let output = "";
  let index = 0;
  while (index < source.length) {
    if (source[index] === "`") {
      const close = source.indexOf("`", index + 1);
      if (close > index + 1) { output += source.slice(index + 1, close); index = close + 1; continue; }
    }
    // An inline image reads as its alt text in previews.
    if (source[index] === "!" && source[index + 1] === "[") {
      const labelEnd = source.indexOf("](", index + 2);
      const urlEnd = labelEnd < 0 ? -1 : source.indexOf(")", labelEnd + 2);
      if (labelEnd >= index + 2 && urlEnd > labelEnd + 2 && imageReference(source.slice(labelEnd + 2, urlEnd))) {
        output += source.slice(index + 2, labelEnd).trim() || "Image"; index = urlEnd + 1; continue;
      }
    }
    if (source[index] === "[") {
      const labelEnd = source.indexOf("](", index + 1);
      const urlEnd = labelEnd < 0 ? -1 : source.indexOf(")", labelEnd + 2);
      if (labelEnd > index + 1 && urlEnd > labelEnd + 2) {
        const label = source.slice(index + 1, labelEnd);
        const url = source.slice(labelEnd + 2, urlEnd);
        if (isSafeLinkUrl(url) || (source[index - 1] !== "!" && localFileUrlPath(unwrapLinkTarget(url)))) {
          output += inlinePlainText(label); index = urlEnd + 1; continue;
        }
        output += source.slice(index, urlEnd + 1); index = urlEnd + 1; continue;
      }
    }
    if (source.startsWith("**", index)) {
      const close = source.indexOf("**", index + 2);
      if (close > index + 2) { output += inlinePlainText(source.slice(index + 2, close)); index = close + 2; continue; }
    }
    if (source.startsWith("~~", index)) {
      const close = strikeEnd(source, index);
      if (close) { output += inlinePlainText(source.slice(index + 2, close)); index = close + 2; continue; }
    }
    if (source[index] === "*" && source[index + 1] !== "*") {
      const close = source.indexOf("*", index + 1);
      if (close > index + 1) { output += inlinePlainText(source.slice(index + 1, close)); index = close + 1; continue; }
    }
    output += source[index];
    index += 1;
  }
  return output;
}

function renderList(document: Document, lines: string[], start: number, baseIndent: number, ordered: boolean, nested = false): { node: HTMLElement; next: number } {
  const list = document.createElement(ordered ? "ol" : "ul");
  list.className = nested ? "markdown-list markdown-list-nested" : "markdown-list";
  let index = start;
  while (index < lines.length) {
    const marker = listMarker(lines[index]!);
    if (!marker || marker.indent !== baseIndent || marker.ordered !== ordered) break;
    const item = document.createElement("li");
    const task = TASK.exec(marker.content);
    if (task) {
      item.className = "markdown-task";
      const box = document.createElement("span"); box.className = "markdown-task-box"; box.dataset.done = String(task[1] !== " ");
      box.setAttribute("role", "img"); box.setAttribute("aria-label", task[1] === " " ? "To do" : "Done");
      item.append(box);
    }
    appendInline(document, item, task ? marker.content.slice(task[0].length) : marker.content);
    index += 1;
    while (index < lines.length) {
      const line = lines[index]!;
      if (!line.trim()) break;
      const nestedMarker = listMarker(line);
      if (nestedMarker && nestedMarker.indent > baseIndent) {
        const nestedList = renderList(document, lines, index, nestedMarker.indent, nestedMarker.ordered, true);
        item.append(nestedList.node);
        index = nestedList.next;
        continue;
      }
      if (nestedMarker && nestedMarker.indent <= baseIndent) break;
      if (/^\s+/.test(line)) {
        item.append(document.createTextNode(`\n${line.trim()}`));
        index += 1;
        continue;
      }
      break;
    }
    list.append(item);
    if (index < lines.length && !lines[index]!.trim()) break;
  }
  return { node: list, next: index };
}

/** Render the supported reply subset as safe DOM nodes. */
export function renderMarkdown(document: Document, source: string): HTMLElement[] {
  return pairReplyImages(renderBlocks(document, source, 0));
}

function renderBlocks(document: Document, source: string, quoteDepth: number): HTMLElement[] {
  // Keep original line separators for Copy; prose parsing still uses lines.
  const parts = normalizePlainText(source).split(/(\r\n|\r|\n)/);
  const lines = parts.filter((_, part) => part % 2 === 0);
  const nodes: HTMLElement[] = [];
  let index = 0;
  while (index < lines.length) {
    const line = lines[index]!;
    if (!line.trim()) { index += 1; continue; }

    if (isFence(line)) {
      const fence = FENCE.exec(line)!;
      const info = fence[2]!.trim();
      const [tag = "", ...metadata] = info.split(/\s+/);
      const language = tag.toLowerCase();
      // `html live`, `live-html` and `artifact-html` run as a page; a plain `html` fence stays code.
      const live = language === "live-html" || language === "artifact-html" || language === "html" && metadata[0]?.toLowerCase() === "live";
      if (live && language === "html") metadata.shift();
      const filename = metadata.join(" ").replace(/^(?:title|filename)=["']?(.*?)["']?$/, "$1") || undefined;
      index += 1;
      const start = index;
      while (index < lines.length && !closesFence(lines[index]!, fence[1]!)) index += 1;
      // The separator immediately before a closing fence is structural. All
      // bytes inside the source, including CRLF, tabs and blank lines, survive.
      const literal = index > start ? parts.slice(start * 2, (index - 1) * 2 + 1).join("") : "";
      if (index < lines.length) index += 1;
      const { frame, pre } = createCodeFrame(document, { source: literal, language: live ? "html" : tag, filename });
      nodes.push(frame);
      // A deck's files and live HTML's page come from the reply's machine: they draw when the reply is hydrated.
      if (live || language === "deck") pre.dataset.fence = live ? "live" : "deck";
      else if (["mermaid", "diff", "patch", "chart"].includes(language)) {
        void import("./rich-code").then(({ enhanceCode }) => enhanceCode(pre, language)).catch(() => { pre.dataset.richState = "fallback"; });
      }
      continue;
    }

    const heading = HEADING.exec(line);
    if (heading) {
      const level = Math.min(3, line.trimStart().match(/^#+/)![0].length);
      const lead = document.createElement(`h${Math.min(6, level + REPLY_HEADING_OFFSET)}`); lead.className = `markdown-heading markdown-heading--${level}`;
      const bold = document.createElement("strong"); appendInline(document, bold, heading[1]!); lead.append(bold);
      nodes.push(lead); index += 1; continue;
    }

    if (RULE.test(line)) {
      const rule = document.createElement("hr"); rule.className = "markdown-rule";
      nodes.push(rule); index += 1; continue;
    }

    if (quoteDepth < QUOTE_DEPTH && QUOTE_LINE.test(line)) {
      // A callout is only ever a reply's own block; inside a quote its marker stays literal.
      const callout = quoteDepth === 0 ? CALLOUT.exec(line) : null;
      if (callout) index += 1;
      const body: string[] = [];
      while (index < lines.length && QUOTE_LINE.test(lines[index]!)) {
        body.push(lines[index]!.replace(QUOTE_LINE, "") + (parts[index * 2 + 1] ?? ""));
        index += 1;
      }
      const content = renderBlocks(document, body.join(""), quoteDepth + 1);
      if (!callout) {
        const quote = document.createElement("blockquote"); quote.className = "markdown-quote";
        quote.append(...content); nodes.push(quote); continue;
      }
      const kind = callout[1]!.toLowerCase();
      const label = kind[0]!.toUpperCase() + kind.slice(1);
      const aside = document.createElement("aside");
      aside.className = "markdown-callout"; aside.dataset.kind = kind;
      aside.setAttribute("aria-label", label);
      const title = document.createElement("p"); title.className = "markdown-callout-label";
      const strong = document.createElement("strong"); strong.textContent = label;
      title.append(strong); aside.append(title, ...content);
      nodes.push(aside); continue;
    }

    const marker = listMarker(line);
    if (marker) {
      const rendered = renderList(document, lines, index, marker.indent, marker.ordered);
      nodes.push(rendered.node); index = rendered.next; continue;
    }

    const paragraphLines: string[] = [];
    while (index < lines.length && lines[index]!.trim() && !isBlockStart(lines[index]!)) paragraphLines.push(lines[index++]!);
    if (paragraphLines.length === 0) { paragraphLines.push(line); index += 1; }
    const paragraph = document.createElement("p"); appendInline(document, paragraph, paragraphLines.join("\n")); nodes.push(paragraph);
  }
  return nodes;
}

/** Strip supported formatting for compact conversation-list previews. */
export function plainTextMarkdown(source: string): string {
  const lines = normalizePlainText(source).replace(/\r\n?/g, "\n").split("\n");
  const output: string[] = [];
  let index = 0;
  while (index < lines.length) {
    const line = lines[index]!.replace(/^(?:\s{0,3}>[ \t]?)+/, "");
    if (RULE.test(line)) { index += 1; continue; }
    if (isFence(line)) {
      const opening = FENCE.exec(line)![1]!;
      index += 1;
      while (index < lines.length && !closesFence(lines[index]!, opening)) output.push(lines[index++]!);
      if (index < lines.length) index += 1;
      continue;
    }
    const heading = HEADING.exec(line);
    if (heading) { output.push(inlinePlainText(heading[1]!)); index += 1; continue; }
    const marker = listMarker(line);
    if (marker) { output.push(inlinePlainText(marker.content.replace(TASK, ""))); index += 1; continue; }
    output.push(inlinePlainText(line)); index += 1;
  }
  return output.join(" ").replace(/\s+/g, " ").trim();
}
