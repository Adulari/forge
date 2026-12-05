import { router, usePathname } from "expo-router";
import React, { useEffect, useMemo, useState } from "react";
import { Platform } from "react-native";
import { SafeAreaView } from "react-native-safe-area-context";

import { useAppVersion } from "../lib/appVersion";
import { daemonFailingMessage, detectDaemonFailing, type DaemonFailing } from "../lib/desktopServe";
import { assessCompatibility, mismatchMessage } from "../lib/diagnostics";
import { useDiagnostics } from "../lib/queries";
import { PROTOCOL_VERSION } from "../lib/remoteProtocol";
import { HostPressureBanner } from "./HostPressureBanner";
import { UpdateBannerHost } from "./UpdateBannerHost";
import { Banner } from "./ds/Banner";

function OperationalBanner(props: React.ComponentProps<typeof Banner>) {
  return (
    <SafeAreaView edges={Platform.OS === "ios" ? ["top"] : []}>
      <Banner {...props} />
    </SafeAreaView>
  );
}

const DAEMON_FAILING_POLL_MS = 15_000;

/** Desktop only: the daemon cannot report its own failure, so the shell reads the marker file. */
function useDaemonFailing(): DaemonFailing | null {
  const [failing, setFailing] = useState<DaemonFailing | null>(null);
  useEffect(() => {
    let active = true;
    const poll = () =>
      void detectDaemonFailing().then((next) => {
        if (active) setFailing(next);
      });
    poll();
    const timer = setInterval(poll, DAEMON_FAILING_POLL_MS);
    return () => {
      active = false;
      clearInterval(timer);
    };
  }, []);
  return failing;
}

export function OperationalNotice() {
  const daemonFailing = useDaemonFailing();
  const pathname = usePathname();
  const diagnostics = useDiagnostics();
  const appVersion = useAppVersion();
  const compatibility = useMemo(
    () => assessCompatibility(
      diagnostics.data?.host.protocol,
      diagnostics.data?.host.version,
      PROTOCOL_VERSION,
      appVersion,
    ),
    [appVersion, diagnostics.data?.host.protocol, diagnostics.data?.host.version],
  );

  if (pathname.startsWith("/diagnostics") || pathname.startsWith("/session/")) return null;

  if (daemonFailing) {
    return (
      <OperationalBanner
        tone="danger"
        message={daemonFailingMessage(daemonFailing)}
        maxLines={3}
      />
    );
  }
  if (compatibility.status === "daemon-outdated") {
    return (
      <OperationalBanner
        compact
        tone="warn"
        message={mismatchMessage("daemon-outdated", diagnostics.data?.host.protocol, PROTOCOL_VERSION)}
        actionLabel="Fix"
        onAction={() => router.push("/diagnostics")}
      />
    );
  }
  if (compatibility.status === "client-outdated") {
    return (
      <OperationalBanner
        compact
        tone="warn"
        message={mismatchMessage("client-outdated", diagnostics.data?.host.protocol, PROTOCOL_VERSION)}
        actionLabel="Update"
        onAction={() => router.push("/diagnostics")}
      />
    );
  }
  if (compatibility.status === "client-limited") {
    return (
      <OperationalBanner
        compact
        tone="warn"
        message={compatibility.detail}
        actionLabel="Details"
        onAction={() => router.push("/diagnostics")}
      />
    );
  }
  return (
    <>
      <HostPressureBanner />
      <UpdateBannerHost appVersion={appVersion} />
    </>
  );
}
