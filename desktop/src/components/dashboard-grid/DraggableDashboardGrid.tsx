import {
  Fragment, useEffect, useId, useRef, useState,
  type DragEvent, type PointerEvent as ReactPointerEvent, type ReactNode,
} from "react";
import {
  GRID_ELEMENT_DRAG_MIME, GridHold, createDefaultElementPlacements, detachGridElement,
  loadElementPlacements, loadOrder, moveCard, moveCardDown, moveCardUp, moveGridElementToCard,
  resetOrder, restoreElementPlacements, restoreOrder, returnGridElementToOrigin,
  saveElementPlacements, saveOrder,
  type ElementPlacementMap, type GridCardItem, type GridChildElement, type GridDrag,
} from "./draggableGridModel";
import "./dashboardGrid.css";

interface DraggableDashboardGridProps {
  cards: readonly GridCardItem[];
  renderCard: (card: GridCardItem) => ReactNode;
  renderElement?: (element: GridChildElement, parentCardId: string | null) => ReactNode;
  storageKey?: string;
  elementStorageKey?: string;
}

export function DraggableDashboardGrid({
  cards,
  renderCard,
  renderElement,
  storageKey,
  elementStorageKey,
}: DraggableDashboardGridProps) {
  const hintId = useId();
  const defaults = resetOrder(cards);
  const defaultPlacements = createDefaultElementPlacements(cards);
  const [saved, setSaved] = useState(() => loadOrder(defaults, storageKey));
  const [savedPlacements, setSavedPlacements] = useState<ElementPlacementMap>(() =>
    loadElementPlacements(cards, elementStorageKey),
  );
  const [drag, setDrag] = useState<GridDrag | null>(null);
  const [draggedElementId, setDraggedElementId] = useState<string | null>(null);
  const [announcement, setAnnouncement] = useState("");
  const [hold] = useState(() => new GridHold(setDrag));
  const root = useRef<HTMLDivElement>(null);
  const pointer = useRef<number | null>(null);
  const suppressClick = useRef(false);
  const byId = new Map(cards.map(card => [card.id, card]));
  const allElements = cards.flatMap((card) => (card.elements ?? []).map((el) => ({ element: el, originCardId: card.id })));
  const elementById = new Map(allElements.map((item) => [item.element.id, item]));
  const order = restoreOrder(saved, defaults);
  const visible = order.filter(id => byId.get(id)?.visible !== false);
  const placements = restoreElementPlacements(savedPlacements, cards);
  const detachedElements = allElements.filter(({ element }) => placements[element.id] === null);

  function commitPlacements(next: ElementPlacementMap, message: string) {
    setSavedPlacements(next);
    saveElementPlacements(next, elementStorageKey);
    setAnnouncement(message);
  }

  function handleDetachElement(elementId: string) {
    const info = elementById.get(elementId);
    if (!info) return;
    commitPlacements(
      detachGridElement(placements, elementId),
      `Moved ${info.element.title} onto the main grid.`,
    );
  }

  function handleMoveElementToCard(elementId: string, targetCardId: string) {
    const info = elementById.get(elementId);
    const targetCard = byId.get(targetCardId);
    if (!info || !targetCard) return;
    commitPlacements(
      moveGridElementToCard(placements, elementId, targetCardId, cards),
      `Moved ${info.element.title} into ${targetCard.title}.`,
    );
  }

  function handleReturnElement(elementId: string) {
    const info = elementById.get(elementId);
    if (!info) return;
    commitPlacements(
      returnGridElementToOrigin(placements, elementId, cards),
      `Returned ${info.element.title} to its original card.`,
    );
  }

  function onElementDragStart(event: DragEvent<HTMLElement>, elementId: string) {
    event.stopPropagation();
    if (event.dataTransfer) {
      event.dataTransfer.effectAllowed = "move";
      event.dataTransfer.setData(GRID_ELEMENT_DRAG_MIME, elementId);
      event.dataTransfer.setData("text/plain", elementId);
    }
    setDraggedElementId(elementId);
  }

  function resolveDraggedElementId(event: DragEvent<HTMLElement>): string | null {
    const fromMime = event.dataTransfer?.getData(GRID_ELEMENT_DRAG_MIME) || null;
    const fromPlain = event.dataTransfer?.getData("text/plain") || null;
    const candidate = draggedElementId || fromMime || fromPlain;
    return candidate && elementById.has(candidate) ? candidate : null;
  }

  function commit(next: string[], id?: string) {
    setSaved(next);
    saveOrder(next, storageKey);
    if (!id) {
      setAnnouncement("Default layout restored.");
      return;
    }
    const position = next.filter(cardId => byId.get(cardId)?.visible !== false).indexOf(id) + 1;
    setAnnouncement(`${byId.get(id)?.title}, position ${position} of ${visible.length}.`);
  }

  function restoreCardFocus(index: number) {
    requestAnimationFrame(() => {
      root.current?.querySelector<HTMLElement>(`[data-dashboard-index="${index}"]`)?.focus();
    });
  }

  // eslint-disable-next-line no-restricted-syntax -- window listeners that cancel a drag.
  useEffect(() => {
    function keyDown(event: KeyboardEvent) {
      if (event.key === "Escape") cancelDrag();
    }

    window.addEventListener("keydown", keyDown);
    window.addEventListener("blur", cancelDrag);
    return () => {
      window.removeEventListener("keydown", keyDown);
      window.removeEventListener("blur", cancelDrag);
    };
  });

  // eslint-disable-next-line no-restricted-syntax -- cancel the hold timer on unmount.
  useEffect(() => () => hold.cancel(), [hold]);

  function start(event: ReactPointerEvent<HTMLButtonElement>, id: string, index: number) {
    if (event.button !== 0 || !event.isPrimary || pointer.current !== null) return;
    pointer.current = event.pointerId;
    hold.pointerDown(id, index, { x: event.clientX, y: event.clientY });
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // Pointer capture is unavailable in some synthetic and older environments.
    }
  }

  function move(event: ReactPointerEvent<HTMLButtonElement>) {
    if (event.pointerId !== pointer.current) return;
    const target = hold.dragging
      ? document.elementFromPoint(event.clientX, event.clientY)?.closest<HTMLElement>("[data-dashboard-index]")
      : null;
    const index = target && root.current?.contains(target) ? Number(target.dataset.dashboardIndex) : undefined;
    hold.pointerMove({ x: event.clientX, y: event.clientY }, index);
  }

  function cancelDrag() {
    pointer.current = null;
    hold.cancel();
  }

  function up(event: ReactPointerEvent<HTMLButtonElement>) {
    if (event.pointerId !== pointer.current) return;
    move(event);
    pointer.current = null;
    const result = hold.drop();
    if (!result) return;
    suppressClick.current = true;
    if (order[result.targetIndex] !== result.id) {
      commit(moveCard(order, result.id, result.targetIndex), result.id);
      restoreCardFocus(result.targetIndex);
    }
  }

  function pointerCancel(event: ReactPointerEvent<HTMLButtonElement>) {
    if (event.pointerId === pointer.current) cancelDrag();
  }

  function render(id: string) {
    const card = byId.get(id)!;
    const index = order.indexOf(id);
    const hostedElements = allElements.filter(({ element }) => placements[element.id] === id);
    return (
      <div
        key={id}
        className="dashboard-grid__card"
        data-dashboard-card-id={id}
        data-dashboard-index={index}
        data-drop-target={drag?.targetIndex === index && drag.id !== id ? "true" : undefined}
        role="group"
        tabIndex={0}
        aria-label={card.title}
        aria-describedby={hintId}
        aria-grabbed={drag?.id === id}
        onDragOver={event => {
          if (!draggedElementId && !event.dataTransfer?.types?.includes(GRID_ELEMENT_DRAG_MIME)) return;
          event.preventDefault();
        }}
        onDrop={event => {
          const elId = resolveDraggedElementId(event);
          if (!elId) return;
          event.preventDefault();
          event.stopPropagation();
          setDraggedElementId(null);
          handleMoveElementToCard(elId, id);
        }}
        onContextMenu={event => { if (hold.dragging) event.preventDefault(); }}
        onKeyDown={event => {
          if (event.target !== event.currentTarget || !event.altKey || hold.dragging) return;
          const direction = event.key === "ArrowUp" ? -1 : event.key === "ArrowDown" ? 1 : 0;
          if (!direction) return;
          event.preventDefault();
          const neighbor = visible[visible.indexOf(id) + direction];
          if (!neighbor) return;
          const targetIndex = order.indexOf(neighbor);
          const next = Math.abs(targetIndex - index) === 1
            ? (direction < 0 ? moveCardUp : moveCardDown)(order, id)
            : moveCard(order, id, targetIndex);
          commit(next, id);
          // Reparenting between independent columns can unmount the focused card.
          restoreCardFocus(targetIndex);
        }}
      >
        <button
          type="button"
          className="dashboard-grid__reorder-handle"
          aria-label={`Reorder ${card.title}`}
          aria-describedby={hintId}
          onPointerDown={event => start(event, id, index)}
          onPointerMove={move}
          onPointerUp={up}
          onPointerCancel={pointerCancel}
          onLostPointerCapture={event => { if (event.pointerId === pointer.current) cancelDrag(); }}
        >
          <span aria-hidden="true">↕</span>
        </button>
        {renderCard(card)}
        {hostedElements.length > 0 && (
          <div className="dashboard-grid__elements" data-card-elements={id}>
            {hostedElements.map(({ element, originCardId }) => {
              const moved = originCardId !== id;
              return (
                <div
                  key={element.id}
                  className="dashboard-grid__element"
                  draggable
                  data-grid-element-id={element.id}
                  data-origin-card-id={originCardId}
                  onDragStart={event => onElementDragStart(event, element.id)}
                  onDragEnd={() => setDraggedElementId(null)}
                >
                  <div className="dashboard-grid__element-head">
                    <span>{element.title}</span>
                    <div className="dashboard-grid__element-actions">
                      <button
                        type="button"
                        data-detach-grid-element={element.id}
                        onClick={() => handleDetachElement(element.id)}
                      >
                        Move to grid
                      </button>
                      {moved && (
                        <button
                          type="button"
                          data-return-grid-element={element.id}
                          onClick={() => handleReturnElement(element.id)}
                        >
                          Return
                        </button>
                      )}
                    </div>
                  </div>
                  {renderElement && renderElement(element, id)}
                </div>
              );
            })}
          </div>
        )}
      </div>
    );
  }

  const sections: string[][] = [];
  let narrow: string[] = [];
  for (const id of visible) {
    if (byId.get(id)?.colSpan === 2) {
      if (narrow.length) sections.push(narrow);
      sections.push([id]);
      narrow = [];
    } else {
      narrow.push(id);
    }
  }
  if (narrow.length) sections.push(narrow);

  return (
    <div
      className="dashboard-grid"
      ref={root}
      onPointerDownCapture={() => { suppressClick.current = false; }}
      onClickCapture={event => {
        if (suppressClick.current && event.detail > 0) {
          suppressClick.current = false;
          event.preventDefault();
          event.stopPropagation();
        }
      }}
    >
      <div className="dashboard-grid__controls">
        <span id={hintId}>Hold card to rearrange. With a card focused, use Alt + Up or Down.</span>
        <button
          type="button"
          onClick={() => {
            pointer.current = null;
            hold.cancel();
            setDraggedElementId(null);
            if (allElements.length > 0) {
              setSavedPlacements(defaultPlacements);
              saveElementPlacements(defaultPlacements, elementStorageKey);
            }
            commit(defaults);
          }}
        >
          Reset layout
        </button>
      </div>
      <div className="dashboard-grid__announcement" role="status">{announcement}</div>
      {(detachedElements.length > 0 || draggedElementId !== null) && (
        <div
          className="dashboard-grid__detached-zone"
          data-testid="dashboard-grid-detached-zone"
          onDragOver={event => {
            event.preventDefault();
          }}
          onDrop={event => {
            const elId = resolveDraggedElementId(event);
            if (!elId) return;
            event.preventDefault();
            setDraggedElementId(null);
            handleDetachElement(elId);
          }}
        >
          {detachedElements.map(({ element, originCardId }) => (
            <div
              key={element.id}
              className="dashboard-grid__card dashboard-grid__detached-element"
              draggable
              data-detached-grid-element-id={element.id}
              data-origin-card-id={originCardId}
              onDragStart={event => onElementDragStart(event, element.id)}
              onDragEnd={() => setDraggedElementId(null)}
            >
              <div className="dashboard-grid__element-head">
                <span>{element.title}</span>
                <button
                  type="button"
                  data-return-grid-element={element.id}
                  onClick={() => handleReturnElement(element.id)}
                >
                  Return
                </button>
              </div>
              {renderElement && renderElement(element, null)}
            </div>
          ))}
        </div>
      )}
      {sections.map(section => {
        const split = Math.ceil(section.length / 2);
        const wide = byId.get(section[0])?.colSpan === 2;
        return wide ? <Fragment key={section[0]}>{render(section[0])}</Fragment> : (
          <div className="dashboard-grid__tracks" key={section[0]}>
            <div className="dashboard-grid__column">{section.slice(0, split).map(render)}</div>
            <div className="dashboard-grid__column">{section.slice(split).map(render)}</div>
          </div>
        );
      })}
    </div>
  );
}
