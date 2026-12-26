import { autoUpdate, computePosition, flip, offset, shift, size, type Placement } from "@floating-ui/dom";
import { useEffect, useLayoutEffect, useMemo, useRef, useState, type PointerEvent as ReactPointerEvent, type RefObject } from "react";

export interface UseFloatingPopoverOptions {
  open: boolean;
  onClose: () => void;
  placement?: Placement;
  offsetPx?: number;
  padding?: number;
  matchReferenceWidth?: boolean;
  minHeight?: number;
  returnFocusOnClose?: boolean;
  recomputeDeps?: readonly unknown[];
}

export interface FloatingPopoverPosition {
  left: number;
  top: number;
  width?: number;
  maxHeight: number;
}

type PopoverEntry = {
  triggerRef: { readonly current: HTMLElement | null };
  floatingRef: { readonly current: HTMLElement | null };
};

const openPopovers: PopoverEntry[] = [];

function isInsidePopoverTree(
  entry: PopoverEntry,
  target: Node,
  visited = new Set<PopoverEntry>(),
): boolean {
  if (visited.has(entry)) return false;
  visited.add(entry);
  if (entry.triggerRef.current?.contains(target)) return true;
  const floating = entry.floatingRef.current;
  if (!floating) return false;
  if (floating.contains(target)) return true;
  for (const candidate of openPopovers) {
    if (candidate === entry) continue;
    const candidateTrigger = candidate.triggerRef.current;
    if (candidateTrigger && floating.contains(candidateTrigger) && isInsidePopoverTree(candidate, target, visited)) {
      return true;
    }
  }
  return false;
}

function focusTrigger(element: HTMLElement | null) {
  if (!element) return;
  element.focus();
  if (document.activeElement === element) return;
  element.querySelector<HTMLElement>(
    "button:not(:disabled), input:not(:disabled), [tabindex]:not([tabindex='-1'])",
  )?.focus();
}

export function useFloatingPopover<
  TTrigger extends HTMLElement = HTMLElement,
  TFloating extends HTMLElement = HTMLDivElement,
>({
  open,
  onClose,
  placement = "bottom-start",
  offsetPx = 5,
  padding = 10,
  matchReferenceWidth = true,
  minHeight = 120,
  returnFocusOnClose = true,
  recomputeDeps,
}: UseFloatingPopoverOptions): {
  triggerRef: RefObject<TTrigger | null>;
  floatingRef: RefObject<TFloating | null>;
  position: FloatingPopoverPosition | null;
  floatingProps: { onPointerDown: (event: ReactPointerEvent) => void };
} {
  const triggerRef = useRef<TTrigger | null>(null);
  const floatingRef = useRef<TFloating | null>(null);
  const onCloseRef = useRef(onClose);
  const returnFocusRef = useRef(returnFocusOnClose);
  const updateRef = useRef<(() => void) | null>(null);
  const prevDepsRef = useRef<readonly unknown[] | undefined>(recomputeDeps);
  const [position, setPosition] = useState<FloatingPopoverPosition | null>(null);

  onCloseRef.current = onClose;
  returnFocusRef.current = returnFocusOnClose;

  useLayoutEffect(() => {
    const trigger = triggerRef.current;
    const floating = floatingRef.current;
    if (!open || !trigger || !floating) {
      updateRef.current = null;
      setPosition(null);
      return;
    }

    let cancelled = false;
    const update = () => {
      let measuredWidth: number | undefined;
      let measuredMaxHeight = minHeight;
      void computePosition(trigger, floating, {
        strategy: "fixed",
        placement,
        middleware: [
          offset(offsetPx),
          flip({ padding }),
          shift({ padding }),
          size({
            padding,
            apply({ rects, availableHeight }) {
              if (matchReferenceWidth) {
                measuredWidth = rects.reference.width;
              }
              measuredMaxHeight = Math.max(minHeight, availableHeight);
            },
          }),
        ],
      }).then(({ x, y }) => {
        if (cancelled) return;
        const next: FloatingPopoverPosition = matchReferenceWidth
          ? { left: x, top: y, width: measuredWidth, maxHeight: measuredMaxHeight }
          : { left: x, top: y, maxHeight: measuredMaxHeight };
        setPosition((current) => (
          current
          && current.left === next.left
          && current.top === next.top
          && current.width === next.width
          && current.maxHeight === next.maxHeight
            ? current
            : next
        ));
      });
    };

    updateRef.current = update;
    const cleanup = autoUpdate(trigger, floating, update);
    return () => {
      cancelled = true;
      updateRef.current = null;
      cleanup();
    };
  }, [matchReferenceWidth, minHeight, offsetPx, open, padding, placement]);

  useLayoutEffect(() => {
    const prev = prevDepsRef.current;
    prevDepsRef.current = recomputeDeps;
    if (!open || !recomputeDeps || !prev) return;
    const changed = prev.length !== recomputeDeps.length
      || recomputeDeps.some((dep, index) => !Object.is(dep, prev[index]));
    if (changed) updateRef.current?.();
  });

  useEffect(() => {
    if (!open) return;
    const entry: PopoverEntry = { triggerRef, floatingRef };
    openPopovers.push(entry);

    const onPointerDown = (event: PointerEvent) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (!isInsidePopoverTree(entry, target)) {
        onCloseRef.current();
      }
    };

    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      if (openPopovers[openPopovers.length - 1] !== entry) return;
      event.preventDefault();
      event.stopPropagation();
      onCloseRef.current();
      if (returnFocusRef.current) {
        focusTrigger(triggerRef.current);
      }
    };

    document.addEventListener("pointerdown", onPointerDown);
    document.addEventListener("keydown", onKeyDown, true);
    return () => {
      const index = openPopovers.lastIndexOf(entry);
      if (index >= 0) openPopovers.splice(index, 1);
      document.removeEventListener("pointerdown", onPointerDown);
      document.removeEventListener("keydown", onKeyDown, true);
    };
  }, [open]);

  const floatingProps = useMemo(
    () => ({
      onPointerDown: (event: ReactPointerEvent) => {
        event.stopPropagation();
      },
    }),
    [],
  );

  return { triggerRef, floatingRef, position, floatingProps };
}
