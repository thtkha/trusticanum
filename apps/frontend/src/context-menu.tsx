import { useLayoutEffect, useRef, type ReactNode } from "react";
import { createPortal } from "react-dom";

export type MenuAnchor = { trigger: HTMLButtonElement; x: number; y: number };
export type MenuItem = { label: string; icon?: ReactNode; disabled?: boolean; danger?: boolean; select: () => void };
export type MenuGroup = { label?: string; empty?: string; items: MenuItem[] };

export function contextMenuTrigger(open: (anchor: MenuAnchor) => void, disabled = false) {
  return {
    "aria-haspopup": "menu" as const,
    onContextMenu: (event: React.MouseEvent<HTMLButtonElement>) => {
      event.preventDefault();
      if (!disabled) open({ trigger: event.currentTarget, x: event.clientX, y: event.clientY });
    },
    onKeyDown: (event: React.KeyboardEvent<HTMLButtonElement>) => {
      if (disabled || (event.key !== "ContextMenu" && !(event.key === "F10" && event.shiftKey))) return;
      event.preventDefault();
      const { left, bottom } = event.currentTarget.getBoundingClientRect();
      open({ trigger: event.currentTarget, x: left, y: bottom });
    },
  };
}

export function ContextMenu({ label, anchor, groups, onClose }: {
  label: string; anchor: MenuAnchor; groups: MenuGroup[]; onClose: () => void;
}) {
  const panel = useRef<HTMLDivElement>(null);

  function close(restoreFocus: boolean) {
    onClose();
    if (restoreFocus && anchor.trigger.isConnected) anchor.trigger.focus({ preventScroll: true });
  }

  useLayoutEffect(() => {
    const element = panel.current;
    if (!element) return;
    element.style.left = `${Math.max(4, Math.min(anchor.x, window.innerWidth - element.offsetWidth - 4))}px`;
    element.style.top = `${Math.max(4, Math.min(anchor.y, window.innerHeight - element.offsetHeight - 4))}px`;
    (element.querySelector<HTMLButtonElement>("button:not(:disabled)") ?? element).focus({ preventScroll: true });
    const dismissOutside = (event: PointerEvent) => {
      if (!element.contains(event.target as Node) &&
        !(anchor.trigger.getAttribute("aria-expanded") === "true" && anchor.trigger.contains(event.target as Node))) onClose();
    };
    window.addEventListener("pointerdown", dismissOutside);
    window.addEventListener("resize", onClose);
    window.addEventListener("blur", onClose);
    return () => {
      window.removeEventListener("pointerdown", dismissOutside);
      window.removeEventListener("resize", onClose);
      window.removeEventListener("blur", onClose);
    };
  }, [anchor, onClose]);

  return createPortal(<div ref={panel} className="workspace-context-menu" role="menu" aria-label={label}
    tabIndex={-1} onContextMenu={event => event.preventDefault()} onKeyDown={event => {
      if (event.key === "Escape" || event.key === "Tab") {
        if (event.key === "Escape") event.preventDefault();
        close(true);
        return;
      }
      if (!["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) return;
      event.preventDefault();
      const items = [...event.currentTarget.querySelectorAll<HTMLButtonElement>("button:not(:disabled)")];
      if (!items.length) return;
      const current = items.indexOf(document.activeElement as HTMLButtonElement);
      const next = event.key === "Home" ? 0 : event.key === "End" ? items.length - 1
        : (current + (event.key === "ArrowDown" ? 1 : -1) + items.length) % items.length;
      items[next]?.focus();
    }}>
    {groups.map((group, index) => <div key={index} role="group" aria-label={group.label}>
      {group.label && <div className="workspace-menu-label" aria-hidden>{group.label}</div>}
      {group.empty && <div className="workspace-menu-label">{group.empty}</div>}
      {group.items.map(item => <button key={item.label} type="button" role="menuitem" tabIndex={-1}
        data-danger={item.danger || undefined} disabled={item.disabled} onClick={() => {
          close(true);
          item.select();
        }}>
        {item.icon}<span>{item.label}</span>
      </button>)}
    </div>)}
  </div>, document.body);
}
