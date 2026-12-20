import DOMPurify from "dompurify";

export function isRichText(value: string) {
  return /^<(div|p|h[1-6]|ul|ol|blockquote|pre|table|hr|br|a|img|video|strong|b|em|i|u|s|mark|code)(\s|\/?>)/i.test(value.trimStart());
}

export function sanitizeRichText(content: string) {
  const fragment = DOMPurify.sanitize(content, {
    ALLOWED_TAGS: [
      "div", "p", "br", "strong", "b", "em", "i", "u", "s", "strike",
      "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol", "li", "blockquote",
      "code", "pre", "a", "img", "video", "source", "table", "thead", "tbody", "tr", "th", "td",
      "del", "ins", "mark", "hr", "span", "sub", "sup",
    ],
    ALLOWED_ATTR: [
      "href", "src", "alt", "title", "class", "align", "colspan", "rowspan", "start",
      "controls", "preload", "type", "width", "height", "data-mention-id", "data-doc-id", "data-type", "data-checked",
    ],
    ADD_DATA_URI_TAGS: ["img", "video", "source"],
    ALLOW_DATA_ATTR: false,
    RETURN_DOM_FRAGMENT: true,
  });
  if (!fragment) return "";

  // Code-language classes are part of the editor's storage format.
  fragment.querySelectorAll("[class]").forEach(node => {
    const language = node.tagName === "CODE" &&
      [...node.classList].find(token => /^language-[a-z0-9_-]+$/i.test(token));
    if (language) node.className = language;
    else if (node.classList.contains("doc-mention")) node.className = "doc-mention";
    else node.removeAttribute("class");
  });
  fragment.querySelectorAll("[data-mention-id]").forEach(node => {
    if (node.tagName !== "SPAN" || !/^[a-z0-9_-]{1,64}$/i.test(node.getAttribute("data-mention-id") ?? "")) {
      node.removeAttribute("data-mention-id");
    }
  });
  fragment.querySelectorAll("[data-doc-id]").forEach(node => {
    const docId = node.getAttribute("data-doc-id") ?? "";
    if (!/^[a-z0-9_-]{1,64}$/i.test(docId) || (node.tagName !== "A" && node.tagName !== "SPAN")) {
      node.removeAttribute("data-doc-id");
      return;
    }
    if (node.tagName === "A") {
      const href = node.getAttribute("href") ?? "";
      if (!href.startsWith("/docs?")) node.removeAttribute("href");
      node.classList.add("doc-mention");
    }
  });
  // Task lists are part of the editor's storage format; no other data-type or data-checked is.
  fragment.querySelectorAll("[data-type]").forEach(node => {
    const type = node.getAttribute("data-type");
    if (!((node.tagName === "UL" && type === "taskList") || (node.tagName === "LI" && type === "taskItem"))) {
      node.removeAttribute("data-type");
    }
  });
  fragment.querySelectorAll("[data-checked]").forEach(node => {
    const checked = node.getAttribute("data-checked");
    if (node.getAttribute("data-type") !== "taskItem" || (checked !== "true" && checked !== "false")) {
      node.removeAttribute("data-checked");
    }
  });
  const wrapper = document.createElement("div");
  wrapper.append(fragment);
  return wrapper.innerHTML;
}

/**
 * Read view only: puts a disabled checkbox at the start of each action item, named "Done" or
 * "Open", so assistive technology can tell them apart. Not for the editor, which draws its own.
 * Expects sanitized HTML.
 */
export function addTaskCheckboxes(sanitizedHtml: string) {
  if (!sanitizedHtml.includes("data-type")) return sanitizedHtml;
  const template = document.createElement("template");
  template.innerHTML = sanitizedHtml;
  template.content.querySelectorAll('li[data-type="taskItem"]').forEach(item => {
    const done = item.getAttribute("data-checked") === "true";
    const checkbox = document.createElement("input");
    checkbox.type = "checkbox";
    checkbox.disabled = true;
    checkbox.checked = done;
    if (done) checkbox.setAttribute("checked", "");
    checkbox.setAttribute("aria-label", done ? "Done" : "Open");
    item.prepend(checkbox);
  });
  return template.innerHTML;
}
