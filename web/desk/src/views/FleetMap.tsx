// The map deskd projected, drawn as it was sent. Each station's mark differs by shape as well as by
// colour, and the list beside it names the same stations.
import type { Map as Drawn, MapPoint } from "../api/schema.ts";
import { count } from "../format.ts";
import { Link, withParams } from "../navigation";
import { t } from "../words.ts";
import { stationUrl } from "./Today";

type Presence = keyof typeof t.presence;
const presence = (state: string): Presence => (state === "online" || state === "offline" ? state : "unknown");

function Mark({ state, x, y, r }: { state: Presence; x: number; y: number; r: number }) {
  const look = `map-mark map-${state}`;
  if (state === "offline")
    return <path className={look} d={`M${x} ${y - r * 1.2}l${r * 1.15} ${r * 2}h${-r * 2.3}z`} />;
  if (state === "unknown")
    return <rect className={look} x={x - r} y={y - r} width={2 * r} height={2 * r} rx={2} />;
  return <circle className={look} cx={x} cy={y} r={r} />;
}

function Legend({ states }: { states: Presence[] }) {
  return (
    <ul className="flex flex-wrap gap-x-4 gap-y-1 text-callout text-text-2">
      {states.map((state) => (
        <li key={state} className="flex items-center gap-1.5">
          <svg viewBox="0 0 24 24" width="14" height="14" aria-hidden="true">
            <Mark state={state} x={12} y={13} r={8} />
          </svg>
          {t.presence[state]}
        </li>
      ))}
    </ul>
  );
}

export function FleetMap({ map, only }: { map: Drawn; only?: string }) {
  const states = (["online", "offline", "unknown"] as const).filter((state) =>
    map.points.some((point) => presence(point.presence) === state),
  );
  const silent = map.points.filter((point) => point.presence === "offline").length;
  const label = only
    ? t.station.here(only)
    : map.cells.length
      ? t.stations.mapCells
      : t.stations.mapStations(count(map.points.length), count(silent));
  // What needs a look is drawn last, above the rest.
  const loud = (point: MapPoint) => point.presence === "offline";
  const points = [...map.points.filter((point) => !loud(point)), ...map.points.filter(loud)];
  const mark = (point: MapPoint) => (
    <Mark state={presence(point.presence)} x={point.x} y={point.y} r={only ? 14 : 9} />
  );
  return (
    <figure className="grid gap-2">
      {/* biome-ignore lint/a11y/useSemanticElements: The links inside a picture need their group in it. */}
      <svg
        viewBox={`0 0 ${map.width} ${map.height}`}
        role="group"
        aria-label={label}
        className="block w-full rounded-control bg-fill"
      >
        <path className="map-land" d={map.land} />
        {points.map((point) =>
          only ? (
            <g key={point.identity}>{mark(point)}</g>
          ) : (
            <Link
              key={point.identity}
              href={stationUrl(point.identity)}
              aria-label={`${point.identity}, ${t.presence[presence(point.presence)]}`}
            >
              <title>{`${point.identity} · ${t.presence[presence(point.presence)]}`}</title>
              {/* A target a finger can hit, larger than the mark. */}
              <circle cx={point.x} cy={point.y} r="18" fill="transparent" />
              {mark(point)}
            </Link>
          ),
        )}
        {map.cells.map((cell) => {
          const says = t.stations.cell(count(cell.stations), count(cell.silent));
          const r = Math.min(46, 18 + 4 * Math.log2(cell.stations + 1));
          return (
            <Link key={cell.area} href={withParams({ area: cell.area, offset: null })} aria-label={says}>
              <title>{says}</title>
              <circle
                className={`map-mark ${cell.silent ? "map-offline" : "map-online"}`}
                cx={cell.x}
                cy={cell.y}
                r={r}
              />
              <text className="map-count text-title2" x={cell.x} y={cell.y}>
                {count(cell.stations)}
              </text>
            </Link>
          );
        })}
      </svg>
      {!only && states.length > 0 && <Legend states={states} />}
    </figure>
  );
}
