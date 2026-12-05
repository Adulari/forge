// A poll whose calls never overlap: a tick that arrives while the last call is still running is
// skipped, so a slow answer cannot be overtaken by (and then overwrite) a newer one, and a result
// that lands after `stop` (the component unmounted) is dropped.
export interface SerialPoll {
  tick: () => void;
  stop: () => void;
}

export function createSerialPoll<T>(fetcher: () => Promise<T>, onResult: (value: T) => void): SerialPoll {
  let inFlight = false;
  let stopped = false;
  return {
    tick() {
      if (inFlight || stopped) return;
      inFlight = true;
      fetcher().then(
        (value) => {
          inFlight = false;
          if (!stopped) onResult(value);
        },
        () => {
          inFlight = false;
        },
      );
    },
    stop() {
      stopped = true;
    },
  };
}
