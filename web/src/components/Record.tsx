import { useEffect, useRef } from "react";
import type { Packed } from "../engine/protocol";
import type { Text } from "../i18n";

interface Props {
  moves: Packed[];
  ply: number;
  name: (move: Packed) => string;
  t: Text;
  jump?: (ply: number) => void;
}

export function GameRecord({ moves, ply, name, t, jump }: Props) {
  const list = useRef<HTMLOListElement>(null);
  const end = moves.length;
  useEffect(() => {
    const ol = list.current;
    if (!ol) return;
    // Keep the selected move visible without scrolling the whole page.
    const item = ol.children[ply - 1] as HTMLElement | undefined;
    if (!item) ol.scrollTop = 0;
    else if (item.offsetTop < ol.scrollTop) ol.scrollTop = item.offsetTop;
    else if (item.offsetTop + item.offsetHeight > ol.scrollTop + ol.clientHeight)
      ol.scrollTop = item.offsetTop + item.offsetHeight - ol.clientHeight;
  }, [ply]);

  const targets = [0, Math.max(0, ply - 1), Math.min(ply + 1, end), end];
  return (
    <section
      className="record"
      aria-label={t.moves}
      onKeyDown={(event) => {
        if (!jump || event.altKey || event.metaKey || event.ctrlKey) return;
        const index = ["Home", "ArrowLeft", "ArrowRight", "End"].indexOf(event.key);
        if (index === -1) return;
        event.preventDefault();
        jump(targets[index]);
      }}
    >
      <div className="record-head">
        <h2>
          {t.moves}{" "}
          <span className="count" aria-live={jump ? "polite" : "off"}>
            {ply} / {end}
          </span>
        </h2>
        {jump && (
          <div className="jumps" role="group" aria-label={t.review}>
            {t.jumps.map((label, i) => (
              <button
                key={i}
                title={label}
                aria-label={label}
                aria-disabled={targets[i] === ply}
                onClick={() => {
                  if (targets[i] !== ply) jump(targets[i]);
                }}
              >
                <svg
                  viewBox="0 0 20 20"
                  width="18"
                  height="18"
                  fill="none"
                  stroke="currentColor"
                  strokeWidth="1.8"
                  aria-hidden="true"
                >
                  <g transform={i > 1 ? "translate(20 0) scale(-1 1)" : undefined}>
                    <path d="m13 4-6 6 6 6" />
                    {(i === 0 || i === 3) && <path d="M4 4v12" />}
                  </g>
                </svg>
              </button>
            ))}
          </div>
        )}
      </div>
      <ol ref={list} className="kifu">
        {moves.map((m, i) => (
          <li key={i} aria-current={ply === i + 1 ? "step" : undefined}>
            <button disabled={!jump} onClick={() => jump?.(i + 1)}>
              <span>{i + 1}</span> {name(m)}
            </button>
          </li>
        ))}
      </ol>
    </section>
  );
}
