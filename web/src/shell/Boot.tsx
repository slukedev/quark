import { Mark } from "../brand/Mark";
import { Skeleton } from "../ui/bits";
import s from "./Boot.module.css";

export function Boot() {
  return (
    <div className={s.boot} aria-busy="true" aria-label="Loading">
      <span className={s.mark}>
        <Mark size={36} />
      </span>
    </div>
  );
}

export function PageFallback() {
  return (
    <div className={s.page} aria-busy="true" aria-label="Loading">
      <Skeleton w="38%" h={30} r={6} />
      <Skeleton w="60%" h={16} />
      <div className={s.rows}>
        {Array.from({ length: 5 }, (_, i) => (
          <Skeleton key={i} h={52} r={10} />
        ))}
      </div>
    </div>
  );
}
