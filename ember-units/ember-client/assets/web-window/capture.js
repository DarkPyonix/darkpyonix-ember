// The page as it stands now, for a native app (SPEC FR-L41.1 (4)): one expression whose value is
// the JSON text {"base", "html"}. The web screen window runs it when the person presses the
// native install, and never before.
//
// What a person typed stays in the page: no form value, no text of a textarea or of an editable
// element. Cookies and storage are not read at all. The translator drops the values again.
(() => {
  const root = document.documentElement;
  // An inert document: nothing in the copy loads, runs or is upgraded.
  const copy = document.implementation.createHTMLDocument('').importNode(root, true);
  const from = [root, ...root.querySelectorAll('*')];
  const to = [copy, ...copy.querySelectorAll('*')];

  const SHOWN_VALUES = ['button', 'submit', 'reset', 'checkbox', 'radio'];
  const picture = (source, width, height) => {
    try {
      const canvas = document.createElement('canvas');
      canvas.width = width;
      canvas.height = height;
      canvas.getContext('2d').drawImage(source, 0, 0);
      return canvas.toDataURL('image/png');
    } catch {
      return null; // Its pixels came from another origin: the element stays and is reported.
    }
  };
  const textOf = (sheet) => {
    try {
      return Array.from(sheet.cssRules, (rule) => rule.cssText).join('\n');
    } catch {
      return '';
    }
  };

  from.forEach((old, i) => {
    const now = to[i];
    for (const { name } of [...now.attributes]) {
      if (/^on[a-z]+$/.test(name)) now.setAttribute(name, '');
    }
    switch (old.localName) {
      case 'input':
        if (!SHOWN_VALUES.includes(old.type)) now.removeAttribute('value');
        break;
      case 'textarea':
        now.textContent = '';
        break;
      case 'script':
        now.textContent = '';
        break;
      case 'style':
        // Rules added by script are in the sheet and not in the element's text.
        if (!old.textContent.trim() && old.sheet) now.textContent = textOf(old.sheet);
        break;
      case 'canvas': {
        const url = old.width && old.height ? picture(old, old.width, old.height) : null;
        if (!url) break;
        const image = now.ownerDocument.createElement('img');
        for (const name of ['id', 'class', 'style']) {
          if (now.hasAttribute(name)) image.setAttribute(name, now.getAttribute(name));
        }
        image.setAttribute('src', url);
        image.setAttribute('width', old.clientWidth || old.width);
        image.setAttribute('height', old.clientHeight || old.height);
        image.setAttribute('alt', old.getAttribute('aria-label') || '');
        now.replaceWith(image);
        break;
      }
      case 'img':
        if (/^blob:/i.test(old.currentSrc) && old.naturalWidth) {
          const url = picture(old, old.naturalWidth, old.naturalHeight);
          if (url) now.setAttribute('src', url);
        }
        break;
    }
    if (old.isContentEditable && !(old.parentElement && old.parentElement.isContentEditable)) now.textContent = '';
  });

  for (const sheet of document.adoptedStyleSheets || []) {
    const style = copy.ownerDocument.createElement('style');
    style.textContent = textOf(sheet);
    (copy.querySelector('head') || copy).append(style);
  }
  copy.querySelectorAll('noscript, template, meta').forEach((e) => e.remove());
  // What a shadow root draws is not in the copy. An empty one is named, for the report; a closed
  // one cannot be seen from here.
  from.forEach((old, i) => {
    if (!old.shadowRoot) return;
    const root = copy.ownerDocument.createElement('template');
    root.setAttribute('shadowrootmode', 'open');
    to[i].prepend(root);
  });
  const comments = copy.ownerDocument.createTreeWalker(copy, NodeFilter.SHOW_COMMENT);
  const found = [];
  while (comments.nextNode()) found.push(comments.currentNode);
  found.forEach((c) => c.remove());

  return JSON.stringify({ base: document.baseURI, html: copy.outerHTML });
})()
