// Non-destructive Keyed DOM Morph Reconciler & Crisp Vector Icon Set.
import { BoundedMap, relAgo, relUntil } from '../catalog.js';
import { getIconDataUrl } from '../map/sprites.js';

export const ICONS = {
  fleet: '<circle cx="7.5" cy="7.5" r="2.8"/><circle cx="14.5" cy="9" r="2.2"/><path d="M2.5 17.5c.7-3 2.5-4.5 5-4.5s4.3 1.5 5 4.5M12.5 13.6c.6-.3 1.3-.4 2-.4 1.9 0 3.3 1.2 3.9 3.6"/>',
  command: '<path d="M3.8 5h12.4A1.8 1.8 0 0 1 18 6.8v7.4a1.8 1.8 0 0 1-1.8 1.8H8.6l-3.8 2.8V16H3.8A1.8 1.8 0 0 1 2 14.2V6.8A1.8 1.8 0 0 1 3.8 5z"/><path d="M6.5 9.2h7M6.5 12.2h4.5"/>',
  brain: '<path d="M2.5 11h3l2.3-5.5 3.8 11 2.4-5.5h3.5"/>',
  assets: '<path d="M10 2.8 17.2 6.6v6.8L10 17.2 2.8 13.4V6.6z"/><path d="M2.8 6.6 10 10.4l7.2-3.8M10 10.4v6.8"/>',
  market: '<path d="M3.5 16V9M8.5 16V4.5M13.5 16v-5.5M17.5 16V7.5"/><path d="M2.5 17.5h16"/>',
  town: '<path d="M2.5 17.5h15M4.5 17.5V9.2L10 4.5l5.5 4.7v8.3"/><path d="M8.5 17.5v-4.8h3v4.8"/>',
  settings: '<circle cx="10" cy="10" r="2.8"/><path d="M10 2.5v2.1M10 15.4v2.1M2.5 10h2.1M15.4 10h2.1M4.7 4.7l1.5 1.5M13.8 13.8l1.5 1.5M15.3 4.7l-1.5 1.5M6.2 13.8l-1.5 1.5"/>',
  install: '<rect x="4" y="2.5" width="12" height="15" rx="2.4"/><path d="M10 6.5v5.5M7.6 9.8 10 12.2l2.4-2.4M7.5 14.8h5"/>',
  shield: '<path d="M10 2.4 16.5 5v4.6c0 4.2-2.7 7.1-6.5 8.2-3.8-1.1-6.5-4-6.5-8.2V5z"/><path d="m7.5 10.2 1.8 1.8 3.5-3.6"/>',
  search: '<circle cx="9" cy="9" r="5.5"/><path d="m13.2 13.2 3.8 3.8"/>',
  locate: '<circle cx="10" cy="10" r="3"/><path d="M10 2.5v3M10 14.5v3M2.5 10h3M14.5 10h3"/>',
  swap: '<path d="M4 7h11l-3-3M16 13H5l3 3"/>',
  sun: '<circle cx="10" cy="10" r="3.6"/><path d="M10 2.2v2.1M10 15.7v2.1M2.2 10h2.1M15.7 10h2.1M4.5 4.5l1.5 1.5M14 14l1.5 1.5M15.5 4.5 14 6M6 14l-1.5 1.5"/>',
  moon: '<path d="M15.4 12.6A6.2 6.2 0 0 1 7.4 4.6a6.3 6.3 0 1 0 8 8z"/>',
  auto: '<circle cx="10" cy="10" r="6.8"/><path d="M10 3.2v13.6a6.8 6.8 0 0 0 0-13.6z" fill="currentColor" opacity=".32"/>',
};

export function svgIcon(name, size = 18) {
  return `<svg viewBox="0 0 20 20" width="${size}" height="${size}" aria-hidden="true">${ICONS[name] || ''}</svg>`;
}

export function pxImg(iconName, cls = '') {
  return `<img class="px ${cls}" src="${getIconDataUrl(iconName)}" alt="">`;
}

export function timeAgoEl(epochSeconds) {
  if (!epochSeconds) return '—';
  const sec = Math.round(epochSeconds);
  return `<time data-rel-ago="${sec}">${relAgo(sec)}</time>`;
}

export function timeUntilEl(epochSeconds) {
  if (!epochSeconds) return '';
  const sec = Math.round(epochSeconds);
  return `<time data-rel-until="${sec}">${relUntil(sec)}</time>`;
}

export function isFinePointer() {
  return typeof window !== 'undefined' && Boolean(window.matchMedia?.('(hover: hover) and (pointer: fine)').matches);
}

/* ================================================================ State-Preserving DOM Morpher */
const foldMemory = new BoundedMap(180);

export function recordFoldToggle(detailsEl) {
  if (!(detailsEl instanceof HTMLDetailsElement)) return;
  const key = detailsEl.dataset.fold;
  if (!key) return;
  if (detailsEl.open) foldMemory.set(key, true);
  else foldMemory.delete(key);
}

function getNodeKey(node) {
  if (node.nodeType !== 1) return null;
  return node.getAttribute('data-key') || node.getAttribute('data-fold') || node.id || null;
}

function syncAttributes(liveEl, nextEl, isFocusedInput) {
  const prevAttrs = liveEl.attributes;
  for (let i = prevAttrs.length - 1; i >= 0; i--) {
    const name = prevAttrs[i].name;
    if (isFocusedInput && name === 'value') continue;
    if (liveEl.tagName === 'DETAILS' && name === 'open' && liveEl.dataset.fold) continue;
    if (!nextEl.hasAttribute(name)) {
      liveEl.removeAttribute(name);
    }
  }
  const nextAttrs = nextEl.attributes;
  for (let i = 0; i < nextAttrs.length; i++) {
    const { name, value } = nextAttrs[i];
    if (isFocusedInput && name === 'value') continue;
    if (liveEl.tagName === 'DETAILS' && name === 'open' && liveEl.dataset.fold) continue;
    if (liveEl.getAttribute(name) !== value) {
      liveEl.setAttribute(name, value);
    }
  }

  if (!isFocusedInput) {
    if (liveEl instanceof HTMLInputElement) {
      if (liveEl.type === 'checkbox' || liveEl.type === 'radio') {
        liveEl.checked = nextEl.hasAttribute('checked');
      } else if (liveEl.value !== nextEl.value) {
        liveEl.value = nextEl.value;
      }
    } else if (liveEl instanceof HTMLTextAreaElement) {
      if (liveEl.value !== nextEl.value) liveEl.value = nextEl.value;
    } else if (liveEl instanceof HTMLSelectElement) {
      const wantVal = nextEl.value;
      if (wantVal && liveEl.value !== wantVal) liveEl.value = wantVal;
    }
  }

  if (liveEl instanceof HTMLDetailsElement && liveEl.dataset.fold) {
    const shouldOpen = foldMemory.get(liveEl.dataset.fold) || false;
    if (liveEl.open !== shouldOpen) liveEl.open = shouldOpen;
  }
}

function morphElement(liveNode, nextNode) {
  if (liveNode.nodeType !== nextNode.nodeType) {
    liveNode.replaceWith(nextNode);
    return;
  }
  if (liveNode.nodeType === 3 || liveNode.nodeType === 8) {
    if (liveNode.nodeValue !== nextNode.nodeValue) {
      liveNode.nodeValue = nextNode.nodeValue;
    }
    return;
  }
  if (liveNode.nodeType !== 1) return;
  if (liveNode.tagName !== nextNode.tagName) {
    liveNode.replaceWith(nextNode);
    return;
  }

  // Preserve persistent GPU canvas containers (e.g. candlestick chart stage)
  if (liveNode.hasAttribute('data-preserve-canvas') && nextNode.hasAttribute('data-preserve-canvas')) {
    syncAttributes(liveNode, nextNode, false);
    return;
  }

  const active = document.activeElement;
  const isFocusedInput = liveNode === active && (
    liveNode instanceof HTMLInputElement
    || liveNode instanceof HTMLTextAreaElement
    || liveNode instanceof HTMLSelectElement
  );

  // Preserve user-edited unsubmitted forms inside collapsed/inline cards
  if (isFocusedInput && (liveNode instanceof HTMLTextAreaElement || liveNode instanceof HTMLInputElement)) {
    syncAttributes(liveNode, nextNode, true);
    return;
  }

  const savedScrollTop = liveNode.scrollTop;
  const savedScrollLeft = liveNode.scrollLeft;

  syncAttributes(liveNode, nextNode, isFocusedInput);
  morphChildList(liveNode, nextNode);

  if (savedScrollTop > 0) liveNode.scrollTop = savedScrollTop;
  if (savedScrollLeft > 0) liveNode.scrollLeft = savedScrollLeft;
}

function morphChildList(parentEl, nextParentEl) {
  const keyedExisting = new Map();
  for (let child = parentEl.firstChild; child; child = child.nextSibling) {
    const k = getNodeKey(child);
    if (k) keyedExisting.set(k, child);
  }

  let liveCursor = parentEl.firstChild;
  const nextChildren = Array.from(nextParentEl.childNodes);

  for (const nextChild of nextChildren) {
    const nextKey = getNodeKey(nextChild);

    if (nextKey && keyedExisting.has(nextKey)) {
      const matched = keyedExisting.get(nextKey);
      keyedExisting.delete(nextKey);
      if (matched !== liveCursor) {
        parentEl.insertBefore(matched, liveCursor);
      } else {
        liveCursor = liveCursor.nextSibling;
      }
      morphElement(matched, nextChild);
      continue;
    }

    // Advance past keyed nodes that belong later or will be removed
    while (liveCursor && getNodeKey(liveCursor) && keyedExisting.has(getNodeKey(liveCursor))) {
      const staleKeyed = liveCursor;
      liveCursor = liveCursor.nextSibling;
      keyedExisting.delete(getNodeKey(staleKeyed));
      staleKeyed.remove();
    }

    if (liveCursor && !getNodeKey(liveCursor) && liveCursor.nodeType === nextChild.nodeType && (liveCursor.nodeType !== 1 || liveCursor.tagName === nextChild.tagName)) {
      const target = liveCursor;
      liveCursor = liveCursor.nextSibling;
      morphElement(target, nextChild);
    } else {
      parentEl.insertBefore(nextChild, liveCursor);
    }
  }

  while (liveCursor) {
    const toRemove = liveCursor;
    liveCursor = liveCursor.nextSibling;
    toRemove.remove();
  }
}

const patchingContainers = new WeakSet();

export function patchContainer(container, html, { resetScroll = false } = {}) {
  if (!container || patchingContainers.has(container)) return;
  patchingContainers.add(container);
  try {
    // Snapshot any currently open <details data-fold> in live DOM before patching
    for (const det of container.querySelectorAll('details[data-fold]')) {
      if (det.open) foldMemory.set(det.dataset.fold, true);
    }

    const prevScrollTop = container.scrollTop;
    const tpl = document.createElement('template');
    tpl.innerHTML = html;

    for (const det of tpl.content.querySelectorAll('details[data-fold]')) {
      if (foldMemory.get(det.dataset.fold)) det.setAttribute('open', '');
    }

    morphChildList(container, tpl.content);
    container.scrollTop = resetScroll ? 0 : prevScrollTop;
  } finally {
    patchingContainers.delete(container);
  }
}

export function refreshRelativeTimestamps(rootEl) {
  if (!rootEl || document.hidden) return;
  for (const el of rootEl.querySelectorAll('time[data-rel-ago]')) {
    el.textContent = relAgo(Number(el.dataset.relAgo));
  }
  for (const el of rootEl.querySelectorAll('time[data-rel-until]')) {
    el.textContent = relUntil(Number(el.dataset.relUntil));
  }
}
