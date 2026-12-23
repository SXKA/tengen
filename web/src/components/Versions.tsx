import data from "../engine/revisions.json?raw";
import type { Text } from "../i18n";
import { ENGINES } from "../match/catalog";

const revisions: Record<string, string | null> = JSON.parse(data);

export function Versions({ t }: { t: Text }) {
  return (
    <details className="versions">
      <summary>{t.versions}</summary>
      <dl>
        {Object.entries(revisions).map(([repo, revision]) => {
          const url = "https://github.com/" + repo;
          const names = ENGINES.filter((e) => e.source === url).map((e) => e.name);
          return (
            <div key={repo}>
              <dt>{names.length ? names.join(" / ") : t.rapfiData}</dt>
              <dd>
                {revision ? (
                  <a href={url + "/tree/" + revision} title={revision}>
                    <code>{revision.slice(0, 8)}</code>
                  </a>
                ) : (
                  t.localBuild
                )}
              </dd>
            </div>
          );
        })}
      </dl>
      <a href={`https://github.com/SXKA/tengen/tree/${revisions["SXKA/tengen"] ?? "master"}/web/public/engines`}>
        {t.engineSources}
      </a>
    </details>
  );
}
