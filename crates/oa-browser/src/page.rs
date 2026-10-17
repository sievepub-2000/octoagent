//! What the agent sees of a page: title, address, text, and the elements it can act on, each
//! numbered (the approach of browser-use: the model names an element by its number instead of
//! guessing a selector). Numbers are written into the page as `data-oa-id` and are valid until
//! the next read.

use serde::Deserialize;

/// Interactive elements listed per read.
pub(crate) const MAX_ELEMENTS: usize = 300;

/// One element the agent can click or type into.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct Element {
    #[serde(rename = "i")]
    pub index: u32,
    pub tag: String,
    /// `type` of an input, or its ARIA role.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// Visible text, label, placeholder … (at most 80 characters).
    #[serde(default)]
    pub label: String,
    /// Destination of a link.
    #[serde(default)]
    pub href: String,
}

/// A page as the agent reads it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, serde::Serialize)]
pub struct PageView {
    pub url: String,
    pub title: String,
    pub text: String,
    pub elements: Vec<Element>,
}

impl PageView {
    /// The page as text for the model.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = format!("URL: {}\nTitle: {}\n", self.url, self.title);
        if self.elements.is_empty() {
            out.push_str("\nNo elements to click or type into.\n");
        } else {
            out.push_str("\nElements (use the number with browser.click / browser.type):\n");
            for e in &self.elements {
                let kind = if e.kind.is_empty() {
                    e.tag.clone()
                } else {
                    format!("{}({})", e.tag, e.kind)
                };
                out.push_str(&format!("[{}] {kind} \"{}\"", e.index, e.label));
                if !e.href.is_empty() {
                    out.push_str(&format!(" -> {}", e.href));
                }
                out.push('\n');
            }
        }
        out.push_str("\nPage text:\n");
        out.push_str(&self.text);
        out
    }
}

/// Numbers the visible interactive elements and returns the page as JSON text.
pub(crate) fn snapshot_js(max_text: usize) -> String {
    format!(
        r#"(() => {{
  document.querySelectorAll('[data-oa-id]').forEach(e => e.removeAttribute('data-oa-id'));
  const sel = 'a[href],button,input:not([type=hidden]),select,textarea,summary,[role=button],[role=link],[role=checkbox],[role=radio],[role=tab],[role=menuitem],[role=option],[role=switch],[role=combobox],[onclick],[contenteditable=""],[contenteditable=true]';
  // A cut through an emoji leaves a lone surrogate, which JSON.stringify escapes and serde refuses.
  const wf = s => (s.toWellFormed ? s.toWellFormed() : s.replace(/[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g, '\uFFFD'));
  const out = [];
  let n = 0;
  for (const el of document.querySelectorAll(sel)) {{
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    if (r.width < 1 || r.height < 1 || st.visibility === 'hidden' || st.display === 'none' || el.disabled) continue;
    n += 1;
    el.setAttribute('data-oa-id', String(n));
    const value = el.type === 'password' ? '' : (el.value || '');
    const label = wf((el.getAttribute('aria-label') || el.innerText || value || el.getAttribute('placeholder') ||
      el.getAttribute('title') || el.getAttribute('alt') || el.getAttribute('name') || '').replace(/\s+/g, ' ').trim().slice(0, 80));
    out.push({{ i: n, tag: el.tagName.toLowerCase(), type: el.getAttribute('type') || el.getAttribute('role') || '', label,
      href: el.tagName === 'A' ? wf(el.href) : '' }});
    if (n >= {MAX_ELEMENTS}) break;
  }}
  const text = wf((document.body ? document.body.innerText : '').replace(/\n{{3,}}/g, '\n\n').slice(0, {max_text}));
  return JSON.stringify({{ url: location.href, title: wf(document.title), text, elements: out }});
}})()"#
    )
}

/// Clicks element `index` (links open in this tab).
pub(crate) fn click_js(index: u32) -> String {
    format!(
        r#"(() => {{
  const el = document.querySelector('[data-oa-id="{index}"]');
  if (!el) return 'missing';
  el.scrollIntoView({{ block: 'center' }});
  if (el.tagName === 'A') el.target = '_self';
  el.click();
  return 'ok';
}})()"#
    )
}

/// Puts `text` into element `index` the way typing would (input and change events fire).
pub(crate) fn fill_js(index: u32, text: &str) -> String {
    let literal = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
    format!(
        r#"(() => {{
  const el = document.querySelector('[data-oa-id="{index}"]');
  if (!el) return 'missing';
  el.scrollIntoView({{ block: 'center' }});
  el.focus();
  const text = {literal};
  if (el.isContentEditable) {{
    el.textContent = text;
    el.dispatchEvent(new InputEvent('input', {{ bubbles: true }}));
    return 'ok';
  }}
  const proto = el instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype
    : el instanceof HTMLSelectElement ? HTMLSelectElement.prototype : HTMLInputElement.prototype;
  const setter = Object.getOwnPropertyDescriptor(proto, 'value');
  if (!setter || !setter.set) return 'not-editable';
  setter.set.call(el, text);
  el.dispatchEvent(new Event('input', {{ bubbles: true }}));
  el.dispatchEvent(new Event('change', {{ bubbles: true }}));
  return 'ok';
}})()"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_renders_with_numbered_elements() {
        let page = PageView {
            url: "https://example.org/".into(),
            title: "Example".into(),
            text: "Hello".into(),
            elements: vec![
                Element {
                    index: 1,
                    tag: "a".into(),
                    kind: String::new(),
                    label: "More".into(),
                    href: "https://example.org/more".into(),
                },
                Element {
                    index: 2,
                    tag: "input".into(),
                    kind: "search".into(),
                    label: "搜索".into(),
                    href: String::new(),
                },
            ],
        };
        let text = page.render();
        assert!(
            text.contains("[1] a \"More\" -> https://example.org/more"),
            "{text}"
        );
        assert!(text.contains("[2] input(search) \"搜索\""), "{text}");
        assert!(text.ends_with("Hello"));
    }

    #[test]
    fn read_text_is_made_well_formed_before_it_is_serialised() {
        // `slice` can cut an emoji in half; serde refuses the lone surrogate JSON.stringify writes.
        let js = snapshot_js(100);
        assert!(js.contains("toWellFormed"), "{js}");
        assert!(js.contains("text = wf("), "{js}");
        assert!(js.contains("label = wf("), "{js}");
        assert!(serde_json::from_str::<String>(r#""\ud83d""#).is_err());
    }

    #[test]
    fn typed_text_is_a_safe_javascript_literal() {
        let js = fill_js(3, "a\"b'</script>\n");
        assert!(js.contains(r#"const text = "a\"b'</script>\n";"#), "{js}");
    }
}
