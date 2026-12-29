// `<vs-tree>`, VS Code's tree as a custom element
// (third-party/vscode-tree/README.md). Vite resolves "vs-tree" to the
// bundle Bazel builds (vite.config.ts); these are the parts the app uses.
declare module "vs-tree" {
  export type VsTreeNode = {
    id: string;
    label: string;
    icon?: string;
    kind?: string;
    description?: string;
    /** Drawn at the row's right edge, its digits grouped. */
    count?: number;
    /** What the count says when pointed at. */
    countTitle?: string;
    hasChildren: boolean;
  };
  export type VsTreeViewState = {
    expanded?: string[];
    focus?: string[];
    selection?: string[];
    scrollTop?: number;
  };
  export class VsTree extends HTMLElement {
    dataSource: { getChildren(node: VsTreeNode | null): Promise<VsTreeNode[]> };
    viewState: VsTreeViewState | undefined;
    refresh(node?: VsTreeNode): Promise<void>;
    /** Opens a node the tree holds, loading its children if need be. */
    expand(node: VsTreeNode): Promise<void>;
    /** Selects, focuses and scrolls to a node whose parents are open. */
    select(node: VsTreeNode): void;
    /** Fills a row's label element in place of its text. */
    renderLabel: ((node: VsTreeNode, el: HTMLElement) => void) | null;
    /** CSS for what `renderLabel` draws, inside the element's shadow root. */
    extraCss: string;
    /** Draws every loaded row again. */
    redraw(): void;
    /** What may be dragged and where it may land: `uri` is the text a
     *  dragged row carries (none: it cannot be dragged); `over` what a drop
     *  on `target` does; `drop` does it. `nodes` are rows of this tree, or
     *  null for a drag from elsewhere. */
    dragAndDrop: {
      uri(node: VsTreeNode): string | null;
      over(
        target: VsTreeNode | null,
        nodes: VsTreeNode[] | null,
        event: DragEvent,
      ): "move" | "copy" | null;
      drop(target: VsTreeNode | null, nodes: VsTreeNode[] | null, event: DragEvent): void;
    } | null;
  }
}
