// <vs-tree>: VS Code's AsyncDataTree, built from VS Code's own source, as a
// custom element with its own shadow root. The page hands it a data
// source of plain nodes, `{ id, label, icon?, kind?, description?, count?,
// countTitle?, hasChildren }`; the element keeps VS Code's renderer and delegate plumbing to itself and
// says what is open by id, so a page can save and restore it. It fires
// `select` as the selection moves, `open` on a double-click or Enter and
// `menu` on a right-click. A page may draw a row's label itself
// (`renderLabel`), bring its own styles in (`extraCss`), and say what may
// be dragged and dropped where (`dragAndDrop`).
// What it relies on upstream is in README.md §"Facts", each a test.

import { AsyncDataTree } from 'vscode/src/vs/base/browser/ui/tree/asyncDataTree.js';
import { unthemedListStyles } from 'vscode/src/vs/base/browser/ui/list/listWidget.js';
import { styles as upstreamCss } from 'css-registry';

// The facts test reaches upstream through these, as the element does.
export { AsyncDataTree, unthemedListStyles };

const ROW_HEIGHT = 22;

// VS Code's light theme for a tree, each colour a CSS variable a page can
// set; the defaults upstream are its dark one. Upstream writes each value
// into its CSS as it is, so a `var()` works wherever a colour does. The
// focus is an outline and no fill: a click on a twistie focuses a row
// that is not selected, and a filled one reads as a second selection.
const THEMED = {
  ...unthemedListStyles,
  listFocusBackground: undefined,
  listFocusForeground: 'var(--vs-tree-fg, #1f2328)',
  listActiveSelectionBackground: 'var(--vs-tree-selected-bg, #0060c0)',
  listActiveSelectionForeground: 'var(--vs-tree-selected-fg, #ffffff)',
  listActiveSelectionIconForeground: 'var(--vs-tree-selected-fg, #ffffff)',
  listFocusAndSelectionBackground: 'var(--vs-tree-selected-bg, #0060c0)',
  listFocusAndSelectionForeground: 'var(--vs-tree-selected-fg, #ffffff)',
  listFocusAndSelectionOutline: 'var(--vs-tree-focus, #0090f1)',
  listFocusOutline: 'var(--vs-tree-focus, #0090f1)',
  listInactiveSelectionBackground: 'var(--vs-tree-inactive-selected-bg, #e4e6f1)',
  listInactiveSelectionIconForeground: undefined,
  listHoverBackground: 'var(--vs-tree-hover, #f0f0f0)',
  listDropOverBackground: 'var(--vs-tree-drop-bg, #d6ebff)',
  treeIndentGuidesStroke: 'var(--vs-tree-guide, #a9a9a9)',
  treeInactiveIndentGuidesStroke: 'var(--vs-tree-guide-faint, #a9a9a966)',
};

const OWN_CSS = `
:host { display: block; position: relative; contain: strict;
  font: var(--vs-tree-font, 13px/1.4 system-ui, -apple-system, "Segoe UI", sans-serif);
  color: var(--vs-tree-fg, #1f2328); background: var(--vs-tree-bg, #fff);
  --vscode-focusBorder: var(--vs-tree-focus, #0090f1);
  --vscode-sideBar-background: var(--vs-tree-bg, #fff);
  --vscode-list-hoverBackground: var(--vs-tree-hover, #f0f0f0);
  --vscode-scrollbar-shadow: #0000001f;
  --vscode-widget-border: #d0d7de; }
.frame { position: absolute; inset: 0; }
/* Upstream draws the twistie with the codicon font, and a font declared
   inside a shadow root is never loaded. */
.monaco-tl-twistie.collapsible::before { content: ""; display: inline-block;
  width: 10px; height: 10px; margin: 0 3px; background: currentColor; opacity: .7;
  --chevron: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 10 10'%3E%3Cpath d='M2 3.5l3 3 3-3' fill='none' stroke='black' stroke-width='1.4' stroke-linecap='round' stroke-linejoin='round'/%3E%3C/svg%3E");
  -webkit-mask: var(--chevron) center / contain no-repeat;
  mask: var(--chevron) center / contain no-repeat; }
.monaco-tl-twistie.collapsible.collapsed::before { transform: rotate(-90deg); }
/* A row with nothing to open has a dot where the arrow would be: with a gap
   there, it reads as a child of the open row above it. */
.monaco-tl-twistie:not(.collapsible, .codicon-tree-item-loading)::before { content: "";
  width: 4px; height: 4px; margin: 0 6px; border-radius: 50%;
  background: currentColor; opacity: .45; }
.monaco-tl-twistie.codicon-tree-item-loading::before { content: ""; width: 8px; height: 8px;
  margin: 0 4px; background: none; -webkit-mask: none; mask: none;
  border: 1.5px solid currentColor; border-right-color: transparent;
  border-radius: 50%; transform: none; animation: vs-tree-spin .8s linear infinite; }
@keyframes vs-tree-spin { to { transform: rotate(360deg); } }
.row { display: flex; gap: 6px; align-items: baseline; white-space: nowrap; overflow: hidden; }
.icon { flex: 0 0 auto; width: 16px; height: 16px; align-self: center; object-fit: contain; }
.icon[hidden] { display: none; }
.label { overflow: hidden; text-overflow: ellipsis; }
.kind { opacity: .55; font-size: 11px; text-transform: uppercase; letter-spacing: .03em; }
.desc { opacity: .6; font-size: 12px; }
.count { margin-left: auto; padding: 0 8px 0 12px; opacity: .55; font-size: 11px;
  font-variant-numeric: tabular-nums; }
`;

const ROOT = Object.freeze({ id: '\u0000root', label: '' });

class Renderer {
  templateId = 'node';
  constructor(drawLabel) {
    this.drawLabel = drawLabel;
  }
  renderTemplate(container) {
    const row = container.appendChild(document.createElement('div'));
    row.className = 'row';
    const icon = row.appendChild(document.createElement('img'));
    icon.className = 'icon';
    icon.alt = '';
    const part = (cls) => {
      const el = row.appendChild(document.createElement('span'));
      el.className = cls;
      return el;
    };
    return {
      icon,
      label: part('label'),
      kind: part('kind'),
      desc: part('desc'),
      count: part('count'),
    };
  }
  renderElement(treeNode, _index, template) {
    const node = treeNode.element;
    if (node.icon) template.icon.src = node.icon;
    else template.icon.removeAttribute('src');
    template.icon.hidden = !node.icon;
    if (!this.drawLabel(node, template.label)) template.label.textContent = node.label;
    template.kind.textContent = node.kind ?? '';
    template.desc.textContent = node.description ?? '';
    template.count.textContent = node.count === undefined ? '' : node.count.toLocaleString();
    template.count.title = node.countTitle ?? '';
  }
  disposeTemplate() {}
}

export class VsTree extends HTMLElement {
  #tree;
  #frame;
  #source;
  #restoring;
  #resize;
  // Ids a restored view state had open that the tree has not reached yet:
  // nodes under a parent that was closed when the state was saved. Upstream
  // reopens only what it loads (`a_restore_skips_what_a_closed_parent_hides`),
  // so these are reopened when their parent opens, and kept in `viewState`
  // until then.
  #pending = new Set();
  #extra;
  // `(node, el) => void`: fills a row's label element in place of its text.
  renderLabel = null;
  // `{ uri(node), over(target, nodes, event), drop(target, nodes, event) }`.
  // `uri` is what a row carries when dragged, as text; a row it gives
  // none for cannot be dragged. `over` says what a drop on `target` would
  // do, `'move'`, `'copy'` or null for none; `drop` does it. `nodes` are
  // the rows dragged from this tree, or null for a drag from elsewhere,
  // whose `event.dataTransfer` holds what it carries. `target` is null
  // below the last row.
  dragAndDrop = null;

  constructor() {
    super();
    const root = this.attachShadow({ mode: 'open' });
    const style = root.appendChild(document.createElement('style'));
    style.textContent = upstreamCss.join('\n') + OWN_CSS;
    this.#extra = root.appendChild(document.createElement('style'));
    this.#frame = root.appendChild(document.createElement('div'));
    this.#frame.className = 'frame';
    this.#frame.addEventListener('keydown', (e) => this.#onKeyDown(e), { capture: true });
  }

  // `{ getChildren(node | null): Promise<node[]> }`; null asks for the top.
  set dataSource(source) {
    this.#source = source;
    if (this.isConnected) this.#build();
  }

  // `{ expanded: id[], focus: id[], selection: id[], scrollTop }`, by node id.
  get viewState() {
    if (!this.#tree) return this.#restoring;
    const state = this.#tree.getViewState();
    return { ...state, expanded: [...new Set([...state.expanded, ...this.#pending])] };
  }
  set viewState(state) {
    this.#restoring = state;
    if (this.#tree) this.#build();
  }

  // CSS for what `renderLabel` draws: a page's styles do not reach into
  // the element's shadow root.
  set extraCss(css) {
    this.#extra.textContent = css;
  }
  get extraCss() {
    return this.#extra.textContent;
  }

  // Draws every loaded row again, as after what `renderLabel` reads has
  // changed. Upstream's `rerender()` with no node draws none of them again
  // (README.md §"Facts", `rerender_without_a_node_redraws_nothing`).
  redraw() {
    const tree = this.#tree;
    if (!tree) return;
    const walk = (node) => {
      for (const child of node.children) {
        tree.rerender(child.element);
        if (!child.collapsed) walk(child);
      }
    };
    walk(tree.getNode(ROOT));
  }

  async refresh(node) {
    await this.#tree?.updateChildren(node ?? ROOT, true);
  }

  // Opens `node`, a node the tree holds, loading its children if need be.
  async expand(node) {
    await this.#tree?.expand(node);
  }

  // Selects and focuses `node`, a node the tree holds and draws (its
  // parents open), and scrolls it into view; fires `select`.
  select(node) {
    const tree = this.#tree;
    if (!tree) return;
    tree.setFocus([node]);
    tree.setSelection([node]);
    tree.reveal(node);
  }

  connectedCallback() {
    this.#resize = new ResizeObserver(() => this.#tree?.layout(this.clientHeight, this.clientWidth));
    this.#resize.observe(this);
    if (this.#source && !this.#tree) this.#build();
  }

  disconnectedCallback() {
    this.#resize?.disconnect();
  }

  #build() {
    this.#tree?.dispose();
    this.#frame.replaceChildren();
    const source = this.#source;
    const tree = new AsyncDataTree(
      'vs-tree',
      this.#frame,
      { getHeight: () => ROW_HEIGHT, getTemplateId: () => 'node' },
      [new Renderer((node, el) => this.#drawLabel(node, el))],
      {
        hasChildren: (n) => n === ROOT || !!n.hasChildren,
        getChildren: (n) => source.getChildren(n === ROOT ? null : n),
      },
      {
        identityProvider: { getId: (n) => n.id },
        keyboardNavigationLabelProvider: { getKeyboardNavigationLabel: (n) => n.label },
        typeNavigationEnabled: true,
        expandOnlyOnTwistieClick: true,
        expandOnDoubleClick: false,
        accessibilityProvider: {
          getAriaLabel: (n) => n.label,
          getWidgetAriaLabel: () => this.getAttribute('aria-label') ?? 'Tree',
        },
        dnd: this.#dnd(),
        renderIndentGuides: 'always',
        enableStickyScroll: true,
        stickyScrollMaxItemCount: 4,
        // The arrow's own width.
        indent: 16,
      },
    );
    tree.style(THEMED);
    this.#tree = tree;

    const state = this.#restoring;
    this.#pending = new Set(state?.expanded ?? []);
    tree.onDidChangeCollapseState((e) => {
      const node = e.node.element?.element;
      if (node && node !== ROOT && !e.node.collapsed) this.#reopenUnder(tree, node);
      this.#emit('viewstatechange');
    });
    tree.onDidChangeSelection((e) => this.#emit('select', { nodes: e.elements, event: e.browserEvent }));
    tree.onMouseDblClick((e) => e.element && this.#emit('open', { node: e.element, event: e.browserEvent }));
    tree.onContextMenu((e) => {
      if (!e.element) return;
      e.browserEvent.preventDefault();
      // A mouse's anchor is its event, at `posx`/`posy` in the page; the
      // keyboard's (Shift+F10, the menu key) is the focused row.
      const box = e.anchor instanceof HTMLElement ? e.anchor.getBoundingClientRect() : null;
      const x = box ? box.left : e.anchor.posx - window.scrollX;
      const y = box ? box.bottom : e.anchor.posy - window.scrollY;
      this.#emit('menu', { node: e.element, x, y, event: e.browserEvent });
    });
    tree.onDidScroll(() => this.#emit('viewstatechange'));

    tree.layout(this.clientHeight, this.clientWidth);
    tree.setInput(ROOT, state).then(() => {
      this.#reopenUnder(tree, ROOT);
      this.#emit('ready');
    });
  }

  // Upstream's drag and drop, asking the page's `dragAndDrop` at each
  // step, so a page may set it before or after the tree is built.
  #dnd() {
    const nodesOf = (data) => (Array.isArray(data?.elements) ? data.elements : null);
    return {
      getDragURI: (node) => this.dragAndDrop?.uri(node) ?? null,
      getDragLabel: (nodes) => nodes.map((n) => n.label).join(', '),
      onDragOver: (data, target, _index, _sector, event) => {
        const effect = this.dragAndDrop?.over(target ?? null, nodesOf(data), event) ?? null;
        if (!effect) return { accept: false };
        // VS Code's own numbers: ListDragOverEffectType.Copy is 0, Move 1;
        // TreeDragOverBubble.Down is 0, which lights the target's rows.
        const type = effect === 'copy' ? 0 : 1;
        return { accept: true, bubble: 0, autoExpand: true, effect: { type, position: 'drop-target' } };
      },
      drop: (data, target, _index, _sector, event) => {
        this.dragAndDrop?.drop(target ?? null, nodesOf(data), event);
      },
      dispose() {},
    };
  }

  #drawLabel(node, el) {
    if (!this.renderLabel) return false;
    el.replaceChildren();
    this.renderLabel(node, el);
    return true;
  }

  // Once `parent`'s children are loaded and drawn, reopens those the restored
  // state had open; each one that opens comes back here for its own.
  async #reopenUnder(tree, parent) {
    if (this.#pending.size === 0) return;
    if (parent !== ROOT) await tree.expand(parent);
    if (tree !== this.#tree) return;
    for (const child of tree.getNode(parent).children) {
      const node = child.element;
      if (!this.#pending.delete(node.id)) continue;
      if (child.collapsed) tree.expand(node);
    }
  }

  // Upstream's PageUp/PageDown handler does not wait for the async page
  // step it starts, then reveals the focus that step has just cleared
  // (README.md §"Facts", `page_down_throws_upstream`). This waits for it.
  #onKeyDown(e) {
    if (!this.#tree) return;
    if (e.key === 'Enter') {
      const [node] = this.#tree.getFocus();
      if (node) this.#emit('open', { node });
      return;
    }
    if (e.key !== 'PageDown' && e.key !== 'PageUp') return;
    e.preventDefault();
    e.stopPropagation();
    this.#page(e);
  }

  async #page(e) {
    // AsyncDataTree keeps the ObjectTree it drives here; the paging lives on it.
    const inner = this.#tree.tree;
    if (e.key === 'PageDown') await inner.focusNextPage(e);
    else await inner.focusPreviousPage(e);
    const [focused] = inner.getFocus();
    if (focused) inner.reveal(focused);
  }

  #emit(type, detail) {
    this.dispatchEvent(new CustomEvent(type, { detail, bubbles: true, composed: true }));
  }
}

customElements.define('vs-tree', VsTree);
