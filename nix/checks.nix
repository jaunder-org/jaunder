{ self, system, pkgs, nixpkgs, nixosInternals, packageInternals }:
let
  inherit (nixosInternals) captureEnv e2eOtelCollectorEnv;
  inherit (packageInternals)
    visualFontConfig
    toolchain
    craneLib
    commonArgs
    hostArgs
    wasmTestSrc
    siteSrc
    siteCargoMembers
    wasmTestCargoMembers
    appOfflineCargoHome
    toolsOfflineCargoHome
    workspaceMembers
    cargoTargetSource
    cargoMemberSource
    cargoPackageClosure
    withWorkspacePlaceholders
    sqlxSqlitePatchRoot
    sqlxSqlitePatchSource
    cargoArtifacts
    cargoArtifactsTest
    leanTestProfile
    leanDevAndTestProfile
    jaunderBin
    testSupportBin
    coverageSandboxBin
    doctestsBin
    perfProducerBin
    toolsBuild
    toolsDocTestSrc
    devBin
    devPythonCheck
    devCheckSrc
    cargo-crap
    wasm-bindgen-cli
    wasmTestWebdriverConfig
    csrWasmBundle
    e2ePackage
    nodeModulesSetup
    pgRun
    diagnosticJaunderBin
    diagnosticBaselineJaunderBin
    diagnosticCsrWasmBundle
    diagnosticBaselineCsrWasmBundle
    emacsSrc
    emacsForCi
    ;
  # Only coverage and e2e verdicts are barred from substitution. Static verdicts
  # are sandboxed and input-addressed, so a substituted stamp for an identical
  # derivation is acceptable; see
  # docs/adr/0267-ci-honours-non-substitutable-verdicts.md.
  # These flags do not rerun outputs already valid in the local store. CI
  # honours them too: setup-ci turns off install-nix-action's
  # `always-allow-substitutes = true`, and `dev` fails a verdict step whose
  # output this machine did not build.
  nonSubstitutable =
    derivation:
    if derivation ? overrideAttrs then
      derivation.overrideAttrs (_: {
        allowSubstitutes = false;
        preferLocalBuild = true;
      })
    else
      derivation.overrideTestDerivation (_: {
        allowSubstitutes = false;
        preferLocalBuild = true;
      });
  # The root workspace remains the coverage population. Its Cargo manifests
  # define the recursively discovered local path package build closure.
  coverageMembers = cargoPackageClosure workspaceMembers;
  cargoSourcePath = relative: "${toString ../.}/${relative}";
  siteTargetSource =
    relative: cargoTargetSource siteCargoMembers (cargoSourcePath relative) "regular";
  wasmTestTargetSource =
    relative: cargoTargetSource wasmTestCargoMembers (cargoSourcePath relative) "regular";
  sourceMembershipAssertions =
    assert builtins.elem "tools/performance" siteCargoMembers;
    assert builtins.elem "tools/performance" wasmTestCargoMembers;
    assert (siteTargetSource "tools/performance/Cargo.toml");
    assert (siteTargetSource "tools/performance/src/lib.rs");
    assert (wasmTestTargetSource "tools/performance/Cargo.toml");
    assert (wasmTestTargetSource "tools/performance/src/lib.rs");
    assert !(siteTargetSource "tools/system-artifacts/Cargo.toml");
    assert !(siteTargetSource "tools/doctests/Cargo.toml");
    assert !(siteTargetSource "tools/diagnostic-coverage-runtime/Cargo.toml");
    assert !(wasmTestTargetSource "tools/system-artifacts/Cargo.toml");
    assert !(wasmTestTargetSource "tools/doctests/Cargo.toml");
    assert !(wasmTestTargetSource "tools/diagnostic-coverage-runtime/Cargo.toml");
    assert !(siteTargetSource "tools/host-tool/src/lib.rs");
    assert !(wasmTestTargetSource "tools/host-tool/src/lib.rs");
    true;

  # Coverage source remains bounded to Cargo-recognized package inputs plus the
  # explicit nextest profile, SQLx migration trees, compile-time rust-embed
  # assets and CSR shell, and the immutable backup compatibility corpus consumed
  # at runtime through CARGO_MANIFEST_DIR.
  coverageAuxiliarySource =
    relative:
    relative == ".config/nextest.toml"
    || relative == "csr/index.html"
    || pkgs.lib.hasPrefix "server/assets/" relative
    || pkgs.lib.hasPrefix "storage/migrations/" relative
    || pkgs.lib.hasPrefix "host/system_theme_sources/" relative
    || relative == "testdata/theme-repository/minimal/preview.png"
    || relative == "image-strip/tests/fixtures/jpeg-original.jpg"
    || relative == "image-strip/tests/fixtures/jpeg-clean.jpg"
    || relative == "image-strip/tests/fixtures/png-original.png"
    || relative == "image-strip/tests/fixtures/png-color-original.png"
    || relative == "image-strip/tests/fixtures/apng-default-original.png"
    || relative == "image-strip/tests/fixtures/apng-first-original.png"
    || relative == "image-strip/tests/fixtures/gif-animation-original.gif"
    || relative == "image-strip/tests/fixtures/webp-animation-original.webp"
    || relative == "image-strip/tests/fixtures/heic-original.heic"
    || relative == "image-strip/tests/fixtures/hdr-signal.png"
    || relative == "image-strip/tests/fixtures/jpeg-mpf-trailer-original.jpg"
    || relative == "image-strip/tests/fixtures/heic-idat-original.heic"
    || relative == "image-strip/tests/fixtures/jpeg-gainmap-iso-original.jpg"
    || relative == "image-strip/tests/fixtures/jpeg-gainmap-xmp-original.jpg"
    || relative == "image-strip/tests/fixtures/heic-gainmap-density-original.heic"
    || pkgs.lib.hasPrefix "server/tests/misc/backup_corpus/" relative;
  coverageSrc =
    # Pure source-filter negative case: excluded auxiliary assets cannot perturb
    # coverage source identity.
    assert !(coverageAuxiliarySource "tools/coverage/fixture.css");
    assert !(coverageAuxiliarySource "server/notes.txt");
    assert (coverageAuxiliarySource "server/tests/misc/backup_corpus/index.json");
    assert (coverageAuxiliarySource "storage/migrations/sqlite/0001_create_site_config.sql");
    assert (coverageAuxiliarySource "server/assets/jaunder.css");
    assert (coverageAuxiliarySource "csr/index.html");
    assert (coverageAuxiliarySource "host/system_theme_sources/studio/theme.json");
    assert (coverageAuxiliarySource "host/system_theme_sources/studio/style.css");
    assert (coverageAuxiliarySource "testdata/theme-repository/minimal/preview.png");
    assert !(coverageAuxiliarySource "testdata/unrelated.png");
    assert (builtins.elem "ux-sandbox" coverageMembers);
    assert (cargoMemberSource coverageMembers (cargoSourcePath "ux-sandbox/Cargo.toml") "regular");
    assert (cargoMemberSource coverageMembers (cargoSourcePath "ux-sandbox/tests/public_command.rs") "regular");
    assert !(builtins.elem "tools/system-artifacts" coverageMembers);
    assert !(builtins.elem "tools/coverage" coverageMembers);
    assert !(builtins.elem "tools/doctests" coverageMembers);
    assert !(builtins.elem "tools/diagnostic-coverage-runtime" coverageMembers);
    pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        path: type:
        let
          relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
        in
        # Nix assembly is not coverage source; exclude only its top-level root.
        !(type == "directory" && path == "${toString (craneLib.path ../.)}/nix")
        && !(pkgs.lib.hasInfix "/docs/" path)
        && !(pkgs.lib.hasInfix "/.github/" path)
        && !(pkgs.lib.hasInfix "/elisp/" path)
        && !(pkgs.lib.hasSuffix ".md" path)
        && (
          coverageAuxiliarySource relative
          || cargoMemberSource coverageMembers path type
        );
    };

# #93 / ADR-0032: shared zero-panic gate appended to each e2e testScript.
# A server Rust panic is isolated (tests still pass), so without this it
# gets cached green and stays invisible. Dump the service journal and copy it
# before running the shared Rust verifier from `test-support`. The caller
# records the verifier result before asserting it, so the timing sidecar remains
# recoverable without changing the established panic-before-Playwright failure
# order. It scans raw bytes from the union of the scoped diagnostic stream
# (#144/#227) and the journal fallback, de-duplicates by panic location with the
# scoped record winning, and owns the default-empty source-controlled allowlist.
# The CLI receives the capture directory rather than restating the diagnostic
# filename defined by `host::capture`. Every server instance (#2076) is gated
# over its own journal and capture subdirectory; any failing instance fails
# the lane.
e2ePanicGate = identity: ''
  def verify_instance_panics():
    panic_status = 0
    for index, instance in enumerate(e2e_instances()):
      # The lane suffix lets the producer lift every instance's journal.
      journal = "/tmp/jaunder-journal-instance-%d-${identity}.log" % index
      machine.succeed("journalctl -u " + instance["unit"] + " --no-pager -o cat > " + journal)
      # copy_from_machine's 2nd arg is a target *directory*; "" preserves the
      # lane-qualified source basename in the output.
      _grab(journal)
      instance_status, panic_out = machine.execute(
          "test-support verify-no-panics"
          + " --capture-dir " + instance["captureDir"]
          + " --server-log " + journal
      )
      print("panic-gate", instance["unit"], instance_status)
      print(panic_out)
      panic_status = panic_status or instance_status
    return panic_status

  panic_status = verify_instance_panics()
'';

# The two e2e time budgets, which must stay ordered:
# `playwrightTimeout` < `vmGlobalTimeout`.
#
# Playwright runs under `machine.execute`, whose driver default is
# `timeout=900` — passing no `timeout=` silently caps the Playwright step
# at 15 min. Both budgets are named here so the cap is explicit and the
# ordering is checkable (#130).
#
# The ordering is load-bearing, not cosmetic: when Playwright is the thing
# that expires, `machine.execute` returns 124 and the artifact copies below
# still run (that is why this uses `execute`, not `succeed`). If the driver's
# `globalTimeout` expired first it would kill the VM outright and take every
# diagnostic with it — the exact failure #123/#49 built this path to avoid.
# Outside the full inner cap, allow boot/setup/seed/census, writer shutdown,
# complete lossless capture + integrity reread, zero-panic and phase export.
# Observed readiness ~19 s and result-lift ~145 s exclude other lifecycle work;
# 300 s is a chosen allowance, not a measured bound. A separate 120 s reserve
# covers variance/unmeasured work without promising completion (#1750).
e2ePlaywrightTimeout = 1500;
e2eLifecycleAllowance = 300;
e2eDeadlineReserve = 120;
e2eSeedTraceTimeout = 30;
# The unsplit measurement controls run a browser's whole suite in one VM, so
# they need more Playwright time and root disk (MiB) than one shard (#2092).
e2eControlPlaywrightTimeout = 7200;
e2eControlDiskSize = 4096;

# Performance producers seed larger profiles before measuring. Their browser
# step gets 75 minutes; the VM budget leaves 25 minutes for boot, seed, and
# artifact recovery so the inner timeout remains diagnostic-preserving.
performanceBrowserTimeout = 4500;
performanceGlobalTimeout = 6000;

# #123/#49: run Playwright capturing its exit (NOT machine.succeed, which
# would abort before we copy diagnostics), stream its list-reporter output
# to the build log, copy ALL artifacts out of the VM unconditionally, then
# fail the check only after the copies are safe. The copies land in $out on
# both paths: a failed build's $out survives --keep-failed at its store path,
# where scripts/e2e-workflow lifts it (ADR-0037). Shared by both backends so
# they can't drift.
# VM-local OTel test glue shared by both backends. A systemd unit becomes
# active when the collector process is spawned, before its receivers are
# necessarily listening (#1243), so every initial start and restart probes
# the actual endpoints before any exporter runs. Seed-span verification
# then stops the collector to flush short-lived process spans into the
# JSONL file the VM owns. Each `instances` entry is one Jaunder server unit
# (#2076); see e2eInstances.
e2eOtelTestHelpers = identity: instances: ''
  def e2e_instances():
    return ${builtins.toJSON instances}

  def start_e2e_instances():
    machine.succeed("systemctl start " + " ".join(instance["unit"] for instance in e2e_instances()))
    for instance in e2e_instances():
      machine.wait_for_unit(instance["unit"], timeout=60)
      machine.wait_for_open_port(instance["port"], timeout=30)

  def wait_for_otel_receivers():
    # Complete capture belongs on the driver's disk-backed exchange, not the DB root.
    machine.succeed("test $(findmnt -n -o FSTYPE -T /var/lib/jaunder/capture) = virtiofs")
    machine.succeed("test $(stat -c %d /var/lib/jaunder/capture) != $(stat -c %d /)")
    machine.succeed("test $(stat -c %U:%a /var/lib/jaunder/capture) = jaunder:700")
    machine.succeed("runuser -u jaunder -- test -w /var/lib/jaunder/capture")
    machine.wait_for_open_port(4317, timeout=30)
    machine.wait_for_open_port(4318, timeout=30)

  def retain_e2e_capture():
    import importlib.util

    # Keep every available failure artifact; only the final success path requires
    # a quiesced, byte-exact snapshot. Earlier seed-failure callers ignore errors.
    errors = []
    results: dict[str, tuple[int, str]] = {}
    for label, command in [
      ("hash", "find /var/lib/jaunder/capture -type f -exec sha256sum {} +"),
      ("size", "find /var/lib/jaunder/capture -type f -printf '%s %p\\n'"),
    ]:
      try:
        results[label] = machine.execute(command)
      except Exception as error:
        results[label] = (-1, str(error))
      status, output = results[label]
      print("capture-" + label + " exit=%d" % status)
      print(output)
      if status != 0:
        errors.append("capture " + label + " failed")
    archived = False
    capture_module = None
    try:
      capture_spec = importlib.util.spec_from_file_location("e2e_capture", "${./e2e_capture.py}")
      assert capture_spec is not None and capture_spec.loader is not None, "capture helper unavailable"
      capture_module = importlib.util.module_from_spec(capture_spec)
      capture_spec.loader.exec_module(capture_module)
      # The launcher sets TMPDIR=state_dir; shared_dir is the separate copy exchange.
      capture_module.archive_capture(machine.state_dir / "xchg", machine.out_dir / "capture-${identity}.tar.gz")
      archived = True
      print("capture-host-archive complete")
    except Exception as error:
      errors.append("capture archive failed: " + str(error))
    try:
      assert not errors and archived and capture_module is not None, "capture inventory/archive/lift failed"
      source_hashes = {}
      source_sizes = {}
      prefix = "/var/lib/jaunder/"
      for line in results["hash"][1].splitlines():
        digest, path = line.split(None, 1)
        assert path.startswith(prefix + "capture/"), "unexpected source path"
        name = path.removeprefix(prefix)
        assert name not in source_hashes, "duplicate source hash member"
        source_hashes[name] = digest
      for line in results["size"][1].splitlines():
        size, path = line.split(None, 1)
        assert path.startswith(prefix + "capture/"), "unexpected source path"
        name = path.removeprefix(prefix)
        assert name not in source_sizes, "duplicate source size member"
        source_sizes[name] = int(size)
      assert source_hashes and source_hashes.keys() == source_sizes.keys(), "source populations differ or empty"
      print("capture-source-manifest", json.dumps({"hashes": source_hashes, "bytes": source_sizes}, sort_keys=True))
      actual_hashes, actual_sizes = capture_module.verify_capture_archive(
        machine.out_dir / "capture-${identity}.tar.gz", source_hashes, source_sizes,
      )
      print("capture-integrity-complete", json.dumps({"hashes": actual_hashes, "bytes": actual_sizes}, sort_keys=True))
    except Exception as error:
      errors.append("capture integrity failed: " + str(error))
    for error in errors:
      print(error)
    return errors

  def stop_e2e_capture_writers():
    errors = []
    # The application's provider drain needs the Collector alive until it exits.
    writers = [instance["unit"] for instance in e2e_instances()] + ["otel-collector.service"]
    for service in writers:
      try:
        status, output = machine.execute("systemctl stop " + service)
        print("capture-stop", service, status, output)
        if status != 0:
          errors.append("capture writer stop failed: " + service)
      except Exception as error:
        errors.append("capture writer stop failed: " + service + ": " + str(error))
    for service in writers:
      try:
        status, output = machine.execute("systemctl show " + service + " -p ActiveState -p SubState")
        print("capture-state", service, status, output)
        state = dict(line.split("=", 1) for line in output.splitlines())
        if status != 0 or state != {"ActiveState": "inactive", "SubState": "dead"}:
          errors.append("capture writer not quiescent: " + service)
      except Exception as error:
        errors.append("capture writer state failed: " + service + ": " + str(error))
    return errors

  def assert_seed_storage_spans():
    stop_status, stop_out = machine.execute(
      "systemctl stop otel-collector.service",
      timeout=${toString e2eSeedTraceTimeout},
    )
    if stop_status != 0:
      retain_e2e_capture()
      if stop_status == 124:
        raise AssertionError("seed-collector-stop-timeout: collector stop exceeded ${toString e2eSeedTraceTimeout}s")
      raise AssertionError("seed-collector-stop-failed: " + stop_out)

    verify_status, verify_out = machine.execute(
      "test-support verify-seed-trace --capture-dir /var/lib/jaunder/capture 2>&1",
      timeout=${toString e2eSeedTraceTimeout},
    )
    if verify_status != 0:
      retain_e2e_capture()
      if verify_status == 124:
        raise AssertionError("seed-trace-verifier-timeout: verification exceeded ${toString e2eSeedTraceTimeout}s")
      raise AssertionError(verify_out)

    # Stopping the collector also stopped every instance that requires it.
    machine.succeed("systemctl start otel-collector.service")
    machine.wait_for_unit("otel-collector.service", timeout=60)
    wait_for_otel_receivers()
    start_e2e_instances()
'';

# The NixOS test driver is a Python process, so monotonic timing is available
# without adding a guest dependency. Nix evaluation and realization happen
# before that process starts: preserve those required vocabulary entries as
# explicit unavailable evidence instead of inventing a boundary the VM cannot
# observe. The sidecar lives in the VM long enough to use the established
# diagnostic copy path, keeping successful and --keep-failed outputs identical.
e2ePhaseTimingHelpers = backend: browser: identity: ''
  import base64
  import json
  import shlex
  import time

  e2e_phases: list[dict[str, object]] = [
    {
      "name": "nix-evaluation",
      "duration_ms": None,
      "outcome": "unavailable",
      "detail": "Nix evaluation completes before the NixOS test driver starts.",
      "nix": {
        "classification": "unknown",
        "detail": "The VM cannot observe Nix evaluation.",
      },
    },
    {
      "name": "nix-substitution",
      "duration_ms": None,
      "outcome": "unavailable",
      "detail": "Nix substitution completes before the NixOS test driver starts.",
      "nix": {
        "classification": "unknown",
        "detail": "The VM cannot observe Nix substitution.",
      },
    },
    {
      "name": "nix-local-build",
      "duration_ms": None,
      "outcome": "unavailable",
      "detail": "Nix realization completes before the NixOS test driver starts.",
      "nix": {
        "classification": "unknown",
        "detail": "The VM cannot distinguish a local build from another realization path.",
      },
    },
  ]

  # The wall-clock start places the phase in the host `dev` trace (#2030). It is
  # derived from the same monotonic elapsed time, so a clock step can shift the
  # phase but never change its duration.
  def record_e2e_phase(name, started_at, outcome, detail):
    elapsed = time.monotonic() - started_at
    e2e_phases.append(
      {
        "name": name,
        "started_at_unix_ns": time.time_ns() - int(elapsed * 1_000_000_000),
        "duration_ms": int(elapsed * 1000),
        "outcome": outcome,
        "detail": detail,
      }
    )

  e2e_result_captures: list[dict[str, object]] = []
  retention_errors: list[str] = []

  # BEGIN result capture helper
  def capture_result_file(machine, lane, name, source_path, guest_path, retention_errors, required=False):
    """Observe one producer result and record each guest transfer boundary."""
    node_binary = "${pkgs.nodejs}/bin/node"
    inspect_program = (
      "const fs=require('node:fs'); "
      "const p=process.argv[1]; "
      "try { const size=fs.statSync(p).size; "
      "console.log(JSON.stringify({condition:size===0?'empty':'nonempty'})); } "
      "catch (error) { console.log(JSON.stringify({condition:error.code==='ENOENT'?'missing':'inspection-error',detail:error.message})); }"
    )
    try:
      status, output = machine.execute(
        node_binary + " -e " + shlex.quote(inspect_program) + " " + shlex.quote(source_path)
      )
      if status != 0:
        detail = output.strip() or "guest inspector exited with status %d" % status
        source = {"condition": "inspection-error", "detail": detail}
      else:
        source = json.loads(output)
    except Exception as error:
      source = {"condition": "inspection-error", "detail": str(error)}

    result = {
      "name": name,
      "source": source,
      "source_to_guest": {"outcome": "not-applicable"},
      "guest_to_output": {"outcome": "not-applicable"},
    }
    if source["condition"] == "inspection-error":
      result["source"]["detail"] = "lane %s file %s operation source inspection: %s" % (lane, name, source.get("detail", "unknown error"))
      retention_errors.append(result["source"]["detail"])
      return result
    if source["condition"] == "missing":
      if required:
        retention_errors.append("lane %s file %s operation source inspection: required source is missing" % (lane, name))
      return result

    try:
      status, output = machine.execute(
        "cp -- " + shlex.quote(source_path) + " " + shlex.quote(guest_path)
      )
      if status == 0:
        result["source_to_guest"] = {"outcome": "copied", "file": guest_path}
        try:
          machine.copy_from_machine(guest_path, "")
          result["guest_to_output"] = {"outcome": "copied", "file": guest_path}
        except Exception as error:
          result["guest_to_output"] = {
            "outcome": "copy-error",
            "detail": "lane %s file %s operation guest-to-output copy: %s" % (lane, name, error),
          }
          retention_errors.append(result["guest_to_output"]["detail"])
      else:
        detail = "lane %s file %s operation source-to-guest copy: %s" % (lane, name, output.strip())
        result["source_to_guest"] = {"outcome": "copy-error", "detail": detail}
        retention_errors.append(detail)
        result["guest_to_output"] = {"outcome": "not-applicable"}
    except Exception as error:
      result["source_to_guest"] = {
        "outcome": "copy-error",
        "detail": "lane %s file %s operation source-to-guest copy: %s" % (lane, name, error),
      }
      retention_errors.append(result["source_to_guest"]["detail"])
    return result

  def assert_capture_outcome(pw_status, retention_errors, lane):
    if pw_status == 0:
      assert not retention_errors, "e2e capture retention failed: " + "; ".join(retention_errors)
    assert pw_status == 0, "e2e Playwright failed (exit %d) for %s" % (pw_status, lane)
  # END result capture helper

  def write_e2e_phase_manifest():
    payload = base64.b64encode(
      json.dumps(
        {
          "schema_version": 1,
          "backend": "${backend}",
          "browser": "${browser}",
          "lane": "${identity}",
          "phases": e2e_phases,
          "result_captures": e2e_result_captures,
        },
        separators=(",", ":"),
      ).encode()
    ).decode()
    # Capturing timing must never become the failure reported instead of a
    # Playwright or panic failure. The following unconditional lift still
    # exposes a successfully written sidecar in either output location.
    manifest_status, manifest_out = machine.execute(
      "printf %s " + shlex.quote(payload)
      + " | base64 -d > /tmp/e2e-phase-${identity}.json"
    )
    if manifest_status != 0:
      print("failed to write e2e phase manifest: " + manifest_out)
'';

# One Jaunder server unit per Playwright worker (#2076), each with its own
# port, database, storage root and capture subdirectory. The collector's
# files stay at the capture root. `instanceDb` maps an instance to its
# backend's database URL.
e2eInstances =
  workers: instanceDb:
  pkgs.lib.genList (
    index:
    let
      port = 3000 + index;
      storagePath = "/var/lib/jaunder/data-${toString index}";
    in
    {
      name = "jaunder-${toString index}";
      unit = "jaunder-${toString index}.service";
      inherit port storagePath;
      baseUrl = "http://localhost:${toString port}";
      db = instanceDb { inherit index storagePath; };
      captureDir = "/var/lib/jaunder/capture/instance-${toString index}";
    }
  ) workers;

# Playwright's worker count and per-worker instance map (#2076) as a Python
# string literal for the testScripts' shell commands. Each entry is one server
# instance, bound by a worker's parallel index; it holds the instance's base
# URL, DB and any storage/capture paths that run exports.
e2eInstancesEnv =
  entries:
  builtins.toJSON (
    " JAUNDER_E2E_WORKERS=${toString (builtins.length entries)} JAUNDER_E2E_INSTANCES="
    + pkgs.lib.escapeShellArg (
      builtins.toJSON (map (entry: removeAttrs entry [ "name" "unit" "port" ]) entries)
    )
  );

# The environment every in-guest Playwright run shares: browser and font pins,
# the per-worker instance map (e2eInstancesEnv) whose entries name the
# database, storage and capture paths its seed tools act on, and the
# executable they run. Python string-concatenation pieces, spliced inside each
# caller's `machine.execute(`.
e2ePlaywrightEnv =
  {
    browsers,
    jaunderExecutable,
    instancesEnv,
  }:
  ''
    " PLAYWRIGHT_BROWSERS_PATH=${browsers}"
          + " PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1"
          + " FONTCONFIG_FILE=${visualFontConfig}"
          + ${instancesEnv}
          + " JAUNDER_TEST_IMAGE_DIR=${../image-strip/tests/fixtures}"
          + " JAUNDER_TEST_EXECUTABLE=${jaunderExecutable}"'';

# Where the upgrade check's two phases hand over the baseline state and the
# author's browser session.
upgradeStateDir = "/tmp/upgrade-state";

# The upgrade check's earlier-build half: the earlier e2e package creates and
# verifies the baseline records against the earlier server, using only earlier
# binaries (opening the database with a current one would migrate it early).
# It then upgrades the service in place; the caller's ordinary Playwright run
# is the current build's verification.
e2eUpgradeBaseline =
  {
    upgradeFrom,
    identity,
    instances,
    schemaVersionQuery,
  }:
  let
    # The one server instance both phases verify.
    instance = assert builtins.length instances == 1; builtins.head instances;
  in
  ''
    machine.succeed(
      "mkdir -p ${upgradeStateDir} && cp -r ${upgradeFrom.e2ePackage} /tmp/e2e-baseline"
      + " && chmod -R u+w /tmp/e2e-baseline"
      + " && chown -R jaunder:jaunder /tmp/e2e-baseline ${upgradeStateDir}"
    )
    # As the service user: the seed tools write the site's files (the database,
    # media, the publisher lock) before the earlier server ever has, and the
    # server must still be able to open them.
    baseline_status, baseline_out = machine.execute(
      "cd /tmp/e2e-baseline"
      + " && runuser -u jaunder -- env"
      + " PATH=${upgradeFrom.jaunder}/bin:${upgradeFrom.testSupport}/bin:$PATH"
      + ${e2ePlaywrightEnv {
        inherit (upgradeFrom) browsers;
        jaunderExecutable = "${upgradeFrom.jaunder}/bin/jaunder";
        instancesEnv = e2eInstancesEnv [ instance ];
      }}
      + " JAUNDER_UPGRADE_PHASE=baseline"
      + " JAUNDER_UPGRADE_STATE_DIR=${upgradeStateDir}"
      + " ${upgradeFrom.nodejs}/bin/node node_modules/.bin/playwright test"
      + " --config playwright.config.ts --project chromium-upgrade",
      timeout=${toString e2ePlaywrightTimeout},
    )
    print(baseline_out)
    machine.execute("tar czf /tmp/upgrade-baseline-${identity}.tar.gz -C /tmp/e2e-baseline test-results 2>/dev/null || true")
    machine.copy_from_machine("/tmp/upgrade-baseline-${identity}.tar.gz", "")
    if baseline_status != 0:
      # The ordinary lift below never runs; keep the earlier server's account.
      machine.execute("journalctl --no-pager -o short-precise > /tmp/upgrade-baseline-journal-${identity}.log")
      machine.copy_from_machine("/tmp/upgrade-baseline-journal-${identity}.log", "")
      stop_e2e_capture_writers()
      retain_e2e_capture()
    assert baseline_status == 0, "upgrade baseline phase failed on the earlier build (exit %d) for ${identity}" % baseline_status

    schema_before = machine.succeed("${schemaVersionQuery instance}").strip()
    machine.succeed("/run/current-system/specialisation/upgraded/bin/switch-to-configuration test")
    machine.wait_for_unit("${instance.unit}", timeout=120)
    machine.wait_for_open_port(${toString instance.port}, timeout=60)
    schema_after = machine.succeed("${schemaVersionQuery instance}").strip()
    print("upgrade schema version: earlier=" + schema_before + " current=" + schema_after)
    # The switch must have replaced the running binary, and migrations only
    # move forward.
    machine.succeed(
      "readlink /proc/$(systemctl show -p MainPID --value ${instance.unit})/exe"
      + " | grep -q '^${jaunderBin}/'"
    )
    assert int(schema_after) >= int(schema_before), "upgrade lowered the schema version"
  '';

e2eRunAndCapture =
  {
    backend,
    browser,
    identity,
    shardIndex ? null,
    shardCount ? null,
    projectArgs,
    shardArg,
    # Empty when the lane takes no preflight census.
    expectedCensusProjectArgs,
    expectedCensusTopology,
    traceId,
    traceParent,
    # The lane's server instances, one per worker (e2eInstances). Each worker
    # binds its own instance's DB, storage and capture dir, so the
    # `test-support` helpers it spawns reach that instance.
    instances,
    extraEnv ? "",
    playwrightTimeout,
  }:
  let
    instancesEnv = e2eInstancesEnv instances;
    # Bind only the final test recipe to its clean checkout, not product builds.
    # Dirty flakes cannot attest their entire working tree through a Git revision.
    producerInput = pkgs.writeText "e2e-producer-input-${identity}.json" (builtins.toJSON {
      schema_version = 1;
      lane = identity;
      revision = self.rev or null;
      dirty_revision = self.dirtyRev or null;
    });
  in
  ''
    try:
      producer_input_status, _ = machine.execute("cp ${producerInput} /tmp/e2e/producer-input.json")
      if producer_input_status != 0:
        print("producer-input unavailable before Playwright")
    except Exception:
      print("producer-input unavailable before Playwright")
    ${pkgs.lib.optionalString (expectedCensusProjectArgs != "") ''
    expected_census_status, expected_census_out = machine.execute(
      "cd /tmp/e2e"
      + " && PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright-driver.browsers}"
      + " PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1"
      + " JAUNDER_E2E_CENSUS_PREPARE=1"
      + " JAUNDER_E2E_CENSUS_TOPOLOGY=${expectedCensusTopology}"
      + ${instancesEnv}
      + " ${pkgs.nodejs}/bin/node node_modules/.bin/playwright test"
      + " --list --config playwright.config.ts ${expectedCensusProjectArgs}",
      timeout=${toString e2ePlaywrightTimeout},
    )
    print(expected_census_out)
    assert expected_census_status == 0, "e2e expected census preflight failed for ${expectedCensusTopology}"
    e2e_result_captures.append(capture_result_file(
      machine, "${identity}", "e2e-expected-census.json",
      "/tmp/e2e/test-results/e2e-expected-census.json", "/tmp/e2e-census-${identity}.json",
      retention_errors, required=True,
    ))
    ''}
    ${pkgs.lib.optionalString (expectedCensusProjectArgs == "") ''
    e2e_result_captures.append({
      "name": "e2e-expected-census.json",
      "source": {"condition": "not-applicable"},
      "source_to_guest": {"outcome": "not-applicable"},
      "guest_to_output": {"outcome": "not-applicable"},
    })
    ''}
    gate_started_at = time.monotonic()
    pw_status, pw_out = machine.execute(
      "cd /tmp/e2e"
      + " &&"
      + ${e2ePlaywrightEnv {
        browsers = pkgs.playwright-driver.browsers;
        jaunderExecutable = "${jaunderBin}/bin/jaunder";
        inherit instancesEnv;
      }}
      + " JAUNDER_E2E_PRODUCER_INPUT=/tmp/e2e/producer-input.json"
      + "${extraEnv}"
      + " JAUNDER_E2E_LANE=${identity}"
      + " JAUNDER_E2E_BACKEND=${backend}"
      + " JAUNDER_E2E_BROWSER=${browser}"
      + " JAUNDER_E2E_SHARD_INDEX=${if shardIndex == null then "" else toString shardIndex}"
      + " JAUNDER_E2E_SHARD_COUNT=${if shardCount == null then "" else toString shardCount}"
      + " JAUNDER_E2E_TRACE_ID=${traceId}"
      + " JAUNDER_E2E_TRACEPARENT=${traceParent}"
      + " JAUNDER_E2E_OTLP_HTTP_ENDPOINT=http://127.0.0.1:4318/v1/traces"
      + " ${pkgs.nodejs}/bin/node node_modules/.bin/playwright test"
      + " --config playwright.config.ts"
      + " ${projectArgs}${shardArg}",
      timeout=${toString playwrightTimeout},
    )
    record_e2e_phase(
      "gate-execution",
      gate_started_at,
      "success" if pw_status == 0 else "failed",
      "${backend}/${browser}: Playwright exited with status %d." % pw_status,
    )
    # Stream the Playwright list-reporter output into the build log (-L), so
    # each finished attempt and the failing test + assertion are recoverable
    # from build.log alone, even on a timeout and without --keep-failed.
    print(pw_out)

    # Guest memory headroom (#2092), so a memory failure is diagnosable from the
    # lane alone. Diagnostic only: an incomplete report never fails the lane.
    # It runs before the writers stop, because `systemctl show` no longer
    # reports a stopped unit's peak. Peaks include page cache, and
    # backdoor.service is the driver shell running Playwright and its browsers.
    memory_report = ["playwright-seconds %d" % (time.monotonic() - gate_started_at)]
    try:
      status, samples = machine.execute("journalctl -u lane-memory-sampler.service --no-pager -o cat")
      if status != 0:
        memory_report.append("sampler journal exit=%d" % status)
      available_kib = [int(line.split()[1]) for line in samples.splitlines() if line.startswith("MemAvailable:")]
      memory_report.append("mem-available-samples %d" % len(available_kib))
      if available_kib:
        memory_report.append("min-mem-available-kib %d" % min(available_kib))
      for command in [
        "grep '^MemTotal:' /proc/meminfo",
        "cat /proc/pressure/memory",
        "grep -E '^(oom_kill|allocstall_[a-z0-9]+|pgscan_direct) ' /proc/vmstat",
      ]:
        status, output = machine.execute(command)
        memory_report.append(output.strip() if status == 0 else command + " exit=%d" % status)
      for unit in [instance["unit"] for instance in e2e_instances()] + ["otel-collector.service", "postgresql.service", "backdoor.service"]:
        _, output = machine.execute("systemctl show -p LoadState -p MemoryPeak " + unit)
        state = dict(line.split("=", 1) for line in output.splitlines() if "=" in line)
        if state.get("LoadState") == "loaded":
          memory_report.append("memory-peak " + unit + " " + state.get("MemoryPeak", "unavailable"))
    except Exception as error:
      memory_report.append("memory report incomplete: " + str(error))
    print("\n".join(memory_report))
    try:
      (machine.out_dir / "lane-memory-${identity}.txt").write_text("\n".join(memory_report) + "\n")
    except Exception as error:
      print("memory report not retained: " + str(error))

    # Collect failures without aborting the remaining diagnostic lifts.
    retention_errors.extend(stop_e2e_capture_writers())

    result_lift_started_at = time.monotonic()

    # Copy every diagnostic UNCONDITIONALLY, each guarded so a missing file
    # (e.g. an early crash) never aborts the remaining copies.
    # copy_from_machine's 2nd arg is a target *dir*; "" lands the file flat
    # under the per-backend name carried by the source.
    def _grab(path):
        try:
            status, output = machine.execute("test -e " + path)
            if status == 0:
                machine.copy_from_machine(path, "")
            elif status != 1:
                retention_errors.append("diagnostic existence check failed: " + path + ": " + output)
                print(retention_errors[-1])
        except Exception as error:
            retention_errors.append("diagnostic copy failed: " + path + ": " + str(error))
            print(retention_errors[-1])

    # Separate sidecar: never add metadata to the hashed capture population.
    try:
      producer_input_status, _ = machine.execute("cp /tmp/e2e/producer-input.json /tmp/producer-input-${identity}.json")
      if producer_input_status == 0:
        # Ancillary sidecar: do not add it to capture-integrity error accounting.
        machine.copy_from_machine("/tmp/producer-input-${identity}.json", "")
      else:
        print("producer-input lift unavailable")
    except Exception:
      print("producer-input lift unavailable")
    e2e_result_captures.append(capture_result_file(
      machine, "${identity}", "results.json",
      "/tmp/e2e/test-results/results.json", "/tmp/playwright-report-${identity}.json",
      retention_errors,
    ))
    e2e_result_captures.append(capture_result_file(
      machine, "${identity}", "duration-budget-manifest.json",
      "/tmp/e2e/test-results/duration-budget-manifest.json",
      "/tmp/duration-budget-manifest-${identity}.json", retention_errors,
    ))
    machine.execute("test -s /tmp/e2e/test-results/e2e-lane-manifest.json && cp /tmp/e2e/test-results/e2e-lane-manifest.json /tmp/e2e-lane-manifest-${identity}.json")
    _grab("/tmp/e2e-lane-manifest-${identity}.json")

    machine.execute("tar czf /tmp/playwright-artifacts-${identity}.tar.gz -C /tmp/e2e test-results 2>/dev/null || true")
    _grab("/tmp/playwright-artifacts-${identity}.tar.gz")

    machine.execute("journalctl --no-pager -o short-precise > /tmp/system-journal-${identity}.log")
    _grab("/tmp/system-journal-${identity}.log")

    # Capture-dir contract (#227, #332): the shared helper retains the complete
    # capture directory for ordinary and seed-failure paths alike. It holds diag.log,
    # the collector's flushed otel-traces.jsonl, plus any written mail/websub stream.
    retention_errors.extend(retain_e2e_capture())
    record_e2e_phase(
      "result-lift",
      result_lift_started_at,
      "success" if not retention_errors else "failed",
      "${backend}/${browser}: attempted available Playwright and service diagnostics; retention errors: " + "; ".join(retention_errors),
    )

    post_gate_started_at = time.monotonic()
    ${e2ePanicGate identity}
    record_e2e_phase(
      "post-gate-checks",
      post_gate_started_at,
      "success" if panic_status == 0 else "failed",
      "${backend}/${browser}: zero-panic verifier exited with status %d." % panic_status,
    )
    write_e2e_phase_manifest()
    # The sidecar follows the established unconditional diagnostic lift. If a
    # guest-side write failed, _grab deliberately does not hide the original
    # Playwright or panic verdict while still preserving every other artifact.
    _grab("/tmp/e2e-phase-${identity}.json")

    # Preserve ADR-0032's panic assertion before the Playwright assertion.
    assert panic_status == 0, "e2e zero-panic gate failed (exit %d) for ${identity}; see jaunder-journal-instance-*-${identity}.log + e2e-phase-${identity}.json + build.log" % panic_status

    # A browser failure keeps its original assertion after best-effort capture.
    # Otherwise, missing drain/inventory/tar/copy integrity must not become green.
    # Fail only after all diagnostics are lifted. Ancillary capture failures
    # become blocking only when Playwright itself succeeded.
    assert_capture_outcome(pw_status, retention_errors, "${identity}")
  '';

mkE2eCheck =
  {
    backend,
    checkName,
    browser,
    lane ? null,
    traceId,
    traceParent,
    extraEnv ? "",
    vmMemory ? 2048,
    vmCores ? null,
    producer ? null,
    extraNodeConfig ? (_: { }),
    playwrightTimeout ? e2ePlaywrightTimeout,
    vmGlobalTimeout ? playwrightTimeout + e2eLifecycleAllowance + e2eDeadlineReserve,
    # An earlier build to upgrade from (`mkUpgradeCheck`): { jaunder,
    # testSupport, e2ePackage, nodejs, browsers }. Null for ordinary lanes,
    # which then add no upgrade steps.
    upgradeFrom ? null,
  }:
  assert (producer == null) != (lane == null);
  assert upgradeFrom == null || producer == null;
  let
    # Measurement producers run one server; lanes run one per worker.
    instances = e2eInstances (if lane == null then 1 else lane.workers) backendPolicy.instanceDb;
    postgresName = index: "jaunder_${toString index}";
    backendPolicy =
      if backend == "sqlite" then
        {
          package = pkgs.sqlite;
          instanceDb = { storagePath, ... }: "sqlite:${storagePath}/jaunder.db";
          schemaVersionQuery = instance: "${pkgs.sqlite}/bin/sqlite3 ${instance.storagePath}/jaunder.db 'SELECT MAX(version) FROM _sqlx_migrations'";
          nodeConfig = _: { };
          setupBeforeJaunder = "";
          seedBeforeStart = true;
          seedComments = [
            "  # Seed each instance's fresh, already-migrated DB. This VM is single-use"
            "  # and each instance's boot preStart (`jaunder init`) has already created"
            "  # and migrated an empty DB (incl. migration 0018 reference data);"
            "  # nothing writes user data before this point, so no wipe is needed"
            "  # (#271). Seeding runs against the running instances."
          ];
        }
      else if backend == "postgres" then
        {
          package = pkgs.postgresql_18;
          # One role and database per instance in the lane's one PostgreSQL.
          instanceDb = { index, ... }: "postgres://${postgresName index}:testpassword@127.0.0.1/${postgresName index}";
          schemaVersionQuery = instance: "${pkgs.postgresql_18}/bin/psql -tA ${instance.db} -c 'SELECT MAX(version) FROM _sqlx_migrations'";
          nodeConfig = lib: {
            services.postgresql = {
              enable = true;
              package = pkgs.postgresql_18;
              authentication = ''
                local all all trust
                host all all 0.0.0.0/0 trust
              '';
              settings = {
                listen_addresses = lib.mkForce "*";
              };
            };
          };
          setupBeforeJaunder = ''
            machine.wait_for_unit("postgresql.service", timeout=60)
            machine.succeed("echo testpassword > /run/jaunder-app-role-password")
          '' + pkgs.lib.concatMapStringsSep "" (index: ''

            machine.succeed(
              "${jaunderBin}/bin/jaunder create-pg-db"
              + " --bootstrap-db postgres://postgres@127.0.0.1/postgres"
              + " --app-db postgres://${postgresName index}@127.0.0.1/${postgresName index}"
              + " --app-role-password-file /run/jaunder-app-role-password"
            )
          '') (pkgs.lib.genList (index: index) (builtins.length instances));
          seedBeforeStart = false;
          seedComments = [
            "  # Seed each instance's fresh, already-migrated DB. This VM is single-use;"
            "  # create-pg-db + each instance's delayed boot preStart"
            "  # (`jaunder init`) have already created and migrated an empty DB"
            "  # (incl. migration 0018 reference data), and nothing writes user data"
            "  # before this point, so no TRUNCATE is needed (#271)."
          ];
        }
      else
        throw "unsupported e2e backend `${backend}`";
    seedDefinition = pkgs.lib.concatStringsSep "\n" (
      [
        "def seed_db():"
      ]
      ++ backendPolicy.seedComments
      ++ [
        "  # The collector truncates its trace file on each restart, so each"
        "  # verification sees only the spans of the instance just seeded."
        "  # Seeding runs as the service user against the instance's own storage:"
        "  # its site-config writes create that storage's publisher gate, which the"
        "  # server and the root-run Playwright children share. Created by root,"
        "  # the gate would lock the server out of publishing."
        "  for instance in e2e_instances():"
        "    machine.succeed("
        "      \"runuser -u jaunder -- env JAUNDER_STORAGE_PATH=\" + instance[\"storagePath\"]"
        "      + \" JAUNDER_CAPTURE_DIR=\" + instance[\"captureDir\"]"
        "      + \" JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4317 test-support seed-e2e\""
        "      + \" --db \" + instance[\"db\"]"
        "      + \" --jaunder-bin jaunder\""
        "    )"
        "    assert_seed_storage_spans()"
      ]
    );
    instanceUnits =
      { config, ... }:
      {
        # One unit per instance, each the module's unit with its own port,
        # database, storage root and capture subdirectory (#2076). The whole
        # evaluated serviceConfig carries over, including the ExecStartPre the
        # module's preStart became, which reads this unit's JAUNDER_DB; so the
        # instance must not restate preStart, or init would run twice. The
        # module's environment carries over too, with the per-instance keys
        # overriding it; its PATH is derived from the unit's `path`, which each
        # instance derives again itself. No wantedBy: the test script starts
        # them only after the collector receivers and any backend-specific
        # database setup are ready.
        systemd.services = builtins.listToAttrs (map (instance: {
          inherit (instance) name;
          value = {
            description = "Jaunder E2E instance ${instance.name}";
            after = [ "otel-collector.service" ];
            requires = [ "otel-collector.service" ];
            unitConfig.RequiresMountsFor = [ "/var/lib/jaunder/capture" ];
            inherit (config.systemd.services.jaunder) serviceConfig;
            environment = removeAttrs config.systemd.services.jaunder.environment [ "PATH" ] // {
              JAUNDER_BIND = "127.0.0.1:${toString instance.port}";
              JAUNDER_DB = instance.db;
              JAUNDER_STORAGE_PATH = instance.storagePath;
              JAUNDER_CAPTURE_DIR = instance.captureDir;
              RUST_LOG = "info";
              JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT = "http://127.0.0.1:4317";
              # The SDK's 2048-span queue overflows when a loaded host stalls export,
              # and a lost request span orphans its server-fn child (#2029). Coverage
              # refuses any capture whose diag.log reports such a loss; this headroom
              # keeps ordinary load from causing one. The SDK allocates every slot up
              # front, so it stays a moderate multiple of the default.
              OTEL_BSP_MAX_QUEUE_SIZE = "16384";
            };
          };
        }) instances);
      };
    # SQLite defines its seed helper before VM start, while PostgreSQL does so
    # after package copy.
    beforeMachineStart = if backendPolicy.seedBeforeStart then "\n\n${seedDefinition}\n\n\n" else "\n";
    setupBeforeJaunder =
      if backendPolicy.setupBeforeJaunder == "" then
        "\n"
      else
        "\n${pkgs.lib.removeSuffix "\n" backendPolicy.setupBeforeJaunder}\n\n";
    afterPackageCopy =
      if backendPolicy.seedBeforeStart then "\n\n" else "\n\n\n${seedDefinition}\n\n\n";
  in
  nonSubstitutable (pkgs.testers.nixosTest {
    name = checkName;

    # Caller-selected outer budget for boot, seed, execution, and artifact
    # recovery. Suite caps retain lifecycle headroom; performance producers
    # extend it for canonical dataset seeding. Each inner execution timeout must
    # expire first so diagnostics remain recoverable.
    globalTimeout =
      assert e2eSeedTraceTimeout < playwrightTimeout;
      assert e2eSeedTraceTimeout < vmGlobalTimeout;
      assert producer != null || vmGlobalTimeout >= playwrightTimeout + e2eLifecycleAllowance + e2eDeadlineReserve;
      vmGlobalTimeout;

    nodes.machine =
      { pkgs, lib, ... }:
      {
        imports = [
          self.nixosModules.jaunder
          (backendPolicy.nodeConfig lib)
          (extraNodeConfig { inherit pkgs lib; })
          instanceUnits
        ] ++ lib.optional (upgradeFrom != null) {
          # The earlier build serves first; the `upgraded` specialisation swaps
          # in the current build in place, as an operator's upgrade does. The
          # instance unit inherits the module unit's package.
          services.jaunder.instances.localhost.package = upgradeFrom.jaunder;
          specialisation.upgraded.configuration.services.jaunder.instances.localhost.package = lib.mkForce jaunderBin;
        } ++ lib.optional (lane != null) {
          # Logs guest MemAvailable once a second for the lane's memory report
          # (#2092): the kernel keeps no low-water mark for it.
          systemd.services.lane-memory-sampler = {
            description = "E2E lane guest memory sampler";
            wantedBy = [ "multi-user.target" ];
            before = map (instance: "${instance.name}.service") instances;
            serviceConfig.ExecStart = pkgs.writeShellScript "lane-memory-sampler" ''
              while :; do
                ${pkgs.gnugrep}/bin/grep '^MemAvailable:' /proc/meminfo
                ${pkgs.coreutils}/bin/sleep 1
              done
            '';
          };
        };

        virtualisation.memorySize = vmMemory;
        # Default (null) leaves the nixosTest core count alone. The gate
        # sets 2 to match its worker count: one vCPU would under-stress
        # SQLite write contention and starve the PostgreSQL client render.
        virtualisation.cores = lib.mkIf (vmCores != null) vmCores;
        environment.systemPackages = [
          backendPolicy.package
          pkgs.opentelemetry-collector-contrib
          testSupportBin
          # Theme-package export assertions use this pinned ZIP reader in the VM.
          pkgs.unzip
          # Independent TEST-only image metadata observations, not a runtime editor.
          pkgs.exiftool
          # `jaunder site-config set` seed steps resolve bare `jaunder` here.
          jaunderBin
        ]
        # Only performance producers run perf-producer in the guest; ordinary
        # e2e lanes seed through test-support, so their guests do not install it.
        ++ lib.optional (producer != null) perfProducerBin;
        environment.etc."jaunder-otel-collector.yaml".source = ../end2end/otel-collector.yaml;
        environment.etc."jaunder-otel-processors.yaml".source = ./otel-processors.yaml;

        # The launcher creates this per-machine host exchange before QEMU starts.
        # virtiofsd runs unprivileged in the build sandbox, so the guest sees
        # every file on it owned by the sandbox's build user and group
        # (1000:100, `users`), cannot chown, and fails to create a file for a
        # caller in any other group. The application user and its units take
        # those IDs so they own and can write their private capture.
        virtualisation.sharedDirectories.e2e-capture = {
          source = ''"$TMPDIR"/xchg'';
          target = "/var/lib/jaunder/capture";
          writable = true;
        };
        # The module supplies the jaunder user and the unit each instance runs;
        # its own single-server unit is masked in favour of the instances.
        services.jaunder.instances.localhost = {
          enable = true;
          name = "jaunder";
          bind = "127.0.0.1:3000";
        };
        users.users.jaunder = {
          uid = 1000;
          group = lib.mkForce "users";
        };
        systemd.services.jaunder.serviceConfig.Group = lib.mkForce "users";
        systemd.services.jaunder.enable = false;
        systemd.tmpfiles.rules = [ "d /var/lib/jaunder/capture 0700 jaunder - -" ]
          ++ map (instance: "d ${instance.captureDir} 0700 jaunder - -") instances;
        systemd.services.otel-collector = {
          unitConfig.RequiresMountsFor = [ "/var/lib/jaunder/capture" ];
          description = "Jaunder e2e OTel Collector";
          wantedBy = [ "multi-user.target" ];
          after = [ "network.target" ];
          # The collector configuration reads these runtime endpoints and capture
          # directory through its environment providers.
          environment = e2eOtelCollectorEnv;
          serviceConfig = {
            ExecStart = "${pkgs.opentelemetry-collector-contrib}/bin/otelcol-contrib --config /etc/jaunder-otel-collector.yaml --config /etc/jaunder-otel-processors.yaml";
            Restart = "on-failure";
            RestartSec = "2s";
          };
        };
      };

    testScript =
      if producer == null then
        let
          # Lane metadata belongs only to the ordinary E2E script; custom
          # measurement producers share the VM lifecycle, not that contract.
          inherit (lane)
            identity
            shardIndex
            shardCount
            projectArgs
            shardArg
            expectedCensusProjectArgs
            expectedCensusTopology
            ;
        in
        ''
          ${e2ePhaseTimingHelpers backend browser identity}${e2eOtelTestHelpers identity instances}${beforeMachineStart}vm_startup_started_at = time.monotonic()
          machine.start()
          machine.wait_for_unit("otel-collector.service", timeout=60)
          # `active` precedes the OTLP receiver binds; seeding immediately can
          # export into that gap and leave no trace population to verify.
          wait_for_otel_receivers()${setupBeforeJaunder}start_e2e_instances()
          record_e2e_phase(
            "vm-startup-readiness",
            vm_startup_started_at,
            "success",
            "${backend}/${browser}: VM booted and every Jaunder instance's HTTP readiness port opened.",
          )

          machine.succeed("cp -r ${e2ePackage} /tmp/e2e && chmod -R u+w /tmp/e2e")${afterPackageCopy}# Seed fresh DBs and run the one browser this derivation targets.
          # Browsers run as separate derivations (one VM each) so their state
          # mutations cannot interfere; that also lets CI fan them out.
          ${if upgradeFrom == null then "seed_db()" else e2eUpgradeBaseline {
            inherit upgradeFrom identity instances;
            inherit (backendPolicy) schemaVersionQuery;
          }}
          ${e2eRunAndCapture {
            inherit
              backend
              browser
              identity
              shardIndex
              shardCount
              projectArgs
              shardArg
              expectedCensusProjectArgs
              expectedCensusTopology
              instances
              traceId
              traceParent
              extraEnv
              playwrightTimeout
              ;
          }}
        ''
      else
        producer { inherit backendPolicy instances; };
  });

# Cache-busting salt for e2e measurement runs (#792). Nix caches the e2e
# check derivations, so a repeated `dev trace-analysis run` returns a
# CACHED result rather than re-running the suite — silently handing back
# traces from whenever it was last built, possibly on a CI runner under
# unknown load. Set this to a distinct value per measurement run to force
# a fresh build; REVERT TO "" BEFORE COMMITTING. Empty is a byte-exact
# no-op: it must not change any e2e derivation hash.
e2eSalt = "";

# Enforced by repository-policy's `e2e-scaffold` source contract: a committed non-empty
# salt costs every CI e2e job its cache, and the only symptom is "CI got
# slow" — nothing fails on its own, which is exactly why the guard exists.

# All E2E lanes. backend picks the VM builder; browser selects its one
# Playwright project; traceSeed gives every isolated lane a distinct OTel trace id.
# The catalog independently identifies production shards and disabled unsplit
# controls (scripts/e2e-matrix.jq).
e2eLaneCatalogFile = builtins.fromJSON (builtins.readFile ../end2end/e2e-lanes.json);
e2eLaneCatalog = e2eLaneCatalogFile.lanes;
# Production runs each browser's catalog shard count per backend (Chromium 3,
# Firefox 5: one shard per `shardWeights` part). Disabled unsharded lanes
# are measurement and single-worker diagnostic controls only.
e2eCombos = builtins.filter (lane: lane.enabled) e2eLaneCatalog;
e2eSingleWorkerLanes = builtins.filter (lane: !lane.enabled) e2eLaneCatalog;
e2eFirefoxControlLanes = builtins.filter (lane: lane.browser == "firefox") e2eSingleWorkerLanes;

mkE2eCombo =
  {
    backend,
    browser,
    identity,
    traceSeed,
    enabled,
    # Lanes run their browser's one Playwright project.
    project ? browser,
    shardIndex ? null,
    shardCount ? null,
    # Whether the lane takes the unsharded preflight census of its project.
    census ? true,
    expectedCensusTopology ? "${backend}-${browser}-experimental",
    nameSuffix ? "",
    extraEnv ? "",
    # Playwright workers; the gate retains 2 (#155).
    workers ? 2,
    vmMemory ? 2048,
    vmCores ? null,
    vmDiskSize ? null,
    playwrightTimeout ? e2ePlaywrightTimeout,
    upgradeFrom ? null,
  }:
  let
    # The seed is one or two hex digits (scripts/e2e-matrix.jq), repeated to fill each id.
    repeatSeed = width: pkgs.lib.concatStrings (pkgs.lib.genList (_: traceSeed) (width / builtins.stringLength traceSeed));
    traceId = repeatSeed 32;
    traceParent = "00-${traceId}-${repeatSeed 16}-01";
    projectArgs = "--project ${project}";
    shardArg = pkgs.lib.optionalString (shardIndex != null) " --shard=${toString shardIndex}/${toString shardCount}";
  in
  mkE2eCheck {
    checkName = "jaunder-e2e-${identity}${nameSuffix}";
    # Leave the NixOS disk default untouched unless this caller needs runtime
    # capacity beyond it. Measurement controls retain their existing inputs.
    extraNodeConfig = _: pkgs.lib.optionalAttrs (vmDiskSize != null) {
      virtualisation.diskSize = vmDiskSize;
    };
    # The salt rides the combo's generic extra-env string, which is
    # interpolated into the VM testScript above — so it reaches the
    # derivation hash. The variable itself is inert: nothing reads
    # JAUNDER_E2E_SALT. Changing the hash is its whole job. Spliced here
    # rather than per-family so every combo salts alike.
    extraEnv = extraEnv + pkgs.lib.optionalString (e2eSalt != "") " JAUNDER_E2E_SALT=${e2eSalt}";
    inherit backend browser traceId traceParent vmMemory vmCores playwrightTimeout upgradeFrom;
    lane = {
      inherit
        identity
        shardIndex
        shardCount
        projectArgs
        shardArg
        expectedCensusTopology
        workers
        ;
      expectedCensusProjectArgs = pkgs.lib.optionalString census projectArgs;
    };
  };

# The upgrade check: an earlier Jaunder flake (`previous`, from getFlake) creates
# and verifies the baseline records, the service upgrades in place, and the
# current build verifies the same records. Built on demand by `dev upgrade-test`;
# never a check, so ordinary CI never fetches an earlier revision.
mkUpgradeCheck =
  { previous, backend }:
  let
    earlierPkgs = previous.inputs.nixpkgs.legacyPackages.${system};
    earlier = previous.packages.${system};
  in
  mkE2eCombo {
    inherit backend;
    browser = "chromium";
    identity = "upgrade-${backend}";
    traceSeed = if backend == "sqlite" then "a1" else "a2";
    project = "chromium-upgrade";
    census = false;
    # Both phases verify the records of the one server the earlier build wrote.
    workers = 1;
    enabled = true;
    extraEnv = " JAUNDER_UPGRADE_PHASE=upgraded JAUNDER_UPGRADE_STATE_DIR=${upgradeStateDir}";
    upgradeFrom = {
      jaunder = earlier.jaunder;
      testSupport = earlier.test-support;
      e2ePackage = earlier.e2e-support;
      nodejs = earlierPkgs.nodejs;
      browsers = earlierPkgs.playwright-driver.browsers;
    };
  };

# attr name -> gate check, e.g. { "e2e-sqlite-chromium" = <drv>; ... }
# The gate retains workers=2 (#155) and 2 vCPU: cores >= workers avoids
# in-guest CPU starvation. Firefox lanes get 4 GiB RAM and a 2 GiB root for
# concurrent browsers and temporary tracing: both backends exhausted 3 GiB RAM,
# and a RAM-only repair then exhausted the 1 GiB root. Chromium lanes retain
# 3 GiB. This changes capacity, not concurrency:
# #828 found no admissible 3-worker arm (3 vCPU / 3 GB OOMed; the faster
# 4 vCPU / 4 GB arm increased SQLite flakiness).
# See https://github.com/jaunder-org/jaunder/issues/828.
e2eGateChecks = pkgs.lib.listToAttrs (
  map (c: {
    name = "e2e-${c.identity}";
    value = mkE2eCombo (c // {
      # RETRIES=1: the gate reports a fail-then-pass as `flaky` (exit 0)
      # rather than failing the combo check, containing timeout flakiness
      # (Firefox 5s `expect` races) while results.json records it.
      # Shards are sized by measured duration rather than test count:
      # Playwright weights each `--shard` slice by this per-browser string.
      extraEnv = " JAUNDER_E2E_RETRIES=1"
        + " PWTEST_SHARD_WEIGHTS=${e2eLaneCatalogFile.shardWeights.${c.browser}}";
      expectedCensusTopology = "${c.backend}-${c.browser}-split";
      vmMemory = 3072;
      vmCores = 2;
    } // pkgs.lib.optionalAttrs (c.browser == "firefox") {
      vmMemory = 4096;
      vmDiskSize = 2048;
    });
  }) e2eCombos
);



# Measurement-only Firefox controls retain their unsplit catalog identity while
# varying only the explicitly measured worker and VM resources. They are package
# outputs, never checks, and therefore cannot change the production topology.
mkE2eControlPackages = workers: vmMemory: vmCores:
  pkgs.lib.listToAttrs (
    map (lane: {
      name = "e2e-${lane.backend}-firefox-workers-${toString workers}-control";
      value = mkE2eCombo (lane // {
        extraEnv = " JAUNDER_E2E_RETRIES=1";
        expectedCensusTopology = "${lane.backend}-firefox-workers-${toString workers}-control";
        playwrightTimeout = e2eControlPlaywrightTimeout;
        vmDiskSize = e2eControlDiskSize;
        inherit workers vmMemory vmCores;
      });
    }) e2eFirefoxControlLanes
  );
# Sized from their lane-memory reports (#2092).
e2eWorkers2ControlPackages = mkE2eControlPackages 2 5120 2;
e2eWorkers4ControlPackages = mkE2eControlPackages 4 6144 4;

# Single-worker variants: the disabled unsplit catalog lanes (every
# backend/browser, unsharded) pinned to workers=1, so per-navigation timings
# are free of worker contention.
# That isolation is their whole purpose — use them when the question is
# "what does one navigation cost", not "what does the suite cost". The
# worker count is the ONLY difference from the gate combos (#792), and the
# name says so.
#
# NOT part of the gate — built on demand by
# `dev trace-analysis run --single-worker` (see docs/observability.md).
# They keep the default 2 GB VM, since one worker fits where two Firefox
# workers would OOM it (#61). Note workers=1 also drops chromium's
# whole-test scale to 1.0 from the gate's 1.5 (firefox takes
# max(2.2, contention), so it is unaffected) — see DEFAULT_TEST_BUDGET_MS
# in end2end/tests/fixtures.ts (#270).
e2eSingleWorkerPackages = pkgs.lib.listToAttrs (
  map (c: {
    name = "e2e-${c.backend}-${c.browser}-single-worker";
    value = mkE2eCombo (
      c
      // {
        nameSuffix = "-single-worker";
        census = false;
        workers = 1;
      }
    );
  }) e2eSingleWorkerLanes
);
# A manual producer selects exactly one storage or browser measurement. It
# reuses the e2e VM's backend lifecycle while keeping the gate's default branch
# byte-for-byte stable.
mkPerformanceProducer =
  {
    freshnessNonce,
    profile,
    backend,
    producerKind,
    browser ? null,
    posts ? null,
    authors ? null,
    revisions ? null,
  }:
  assert freshnessNonce != "";
  assert builtins.elem profile [ "small" "medium" "large" ];
  assert builtins.elem backend [ "sqlite" "postgres" ];
  assert builtins.elem producerKind [ "storage" "browser" ];
  assert (producerKind == "browser") == (browser != null);
  assert browser == null || builtins.elem browser [ "chromium" "firefox" ];
  assert posts == null || posts > 0;
  assert authors == null || authors > 0;
  assert revisions == null || revisions > 0;
  let
    selectedBrowser = if browser == null then "chromium" else browser;
    traceDigest = builtins.hashString "sha256" "performance-${freshnessNonce}-${backend}-${selectedBrowser}";
    performanceTraceId = "1${builtins.substring 1 31 traceDigest}";
    performanceParentId = "1${builtins.substring 33 15 traceDigest}";
    performanceDiskSize = {
      small = 2048;
      medium = 8192;
      large = 32768;
    }.${profile};
    performanceTraceParent = "00-${performanceTraceId}-${performanceParentId}-01";
  in
  mkE2eCheck {
    inherit backend;
    checkName = "jaunder-performance-${producerKind}-${backend}-${profile}-${freshnessNonce}";
    browser = selectedBrowser;
    traceId = performanceTraceId;
    traceParent = performanceTraceParent;
    vmGlobalTimeout =
      assert performanceBrowserTimeout < performanceGlobalTimeout;
      performanceGlobalTimeout;
    extraNodeConfig = _: {
      # Performance fixtures need runtime data capacity beyond the closure-sized test disk.
      virtualisation.diskSize = performanceDiskSize;
    };
    # The producer measures one server: the single instance's unit, whose
    # boot preStart initializes its storage root.
    producer = { backendPolicy, instances }: let instance = builtins.head instances; in ''
      import json
      import shlex
      import time

      ${e2eOtelTestHelpers "performance-${backend}-${producerKind}" instances}
      machine.start()
      provisioning_started = time.monotonic_ns()
      machine.wait_for_unit("otel-collector.service", timeout=60)
      wait_for_otel_receivers()
      ${backendPolicy.setupBeforeJaunder}
      machine.succeed("mkdir -p /var/lib/jaunder/performance/fragments /var/lib/jaunder/performance/diagnostics")
      start_e2e_instances()
      provisioning_us = (time.monotonic_ns() - provisioning_started) // 1000

      seeding_started = time.monotonic_ns()
      machine.succeed(
        "JAUNDER_DB=${instance.db}"
        + " test-support perf-seed --profile ${profile}"
        + " --output /var/lib/jaunder/performance"
        + " --storage-path ${instance.storagePath}"
        + "${pkgs.lib.optionalString (posts != null) " --posts ${toString posts}"}"
        + "${pkgs.lib.optionalString (authors != null) " --authors ${toString authors}"}"
        + "${pkgs.lib.optionalString (revisions != null) " --revisions ${toString revisions}"}"
      )
      setup = {
        "provisioning_us": provisioning_us,
        "seeding_us": (time.monotonic_ns() - seeding_started) // 1000,
      }
      machine.succeed(
        "printf %s "
        + shlex.quote(json.dumps(setup, separators=(",", ":")))
        + " > /var/lib/jaunder/performance/setup.json"
      )

      architecture = machine.succeed("uname -m").strip()
      cpu_model = machine.succeed("awk -F ': ' '/^model name/ { print $2; exit }' /proc/cpuinfo").strip()
      identity = {
        "nix_system": "${system}",
        "runner_image": "nixos-vm",
        "runner_architecture": architecture,
        "cpu_model": cpu_model,
        "database_version": "${backendPolicy.package.version}",
        "browser_version": "not-applicable",
        "stable_derivation_identities": [
          { "name": "client", "identity": "${csrWasmBundle.drvPath}" },
          { "name": "producer", "identity": "${perfProducerBin.drvPath}" },
          { "name": "server", "identity": "${jaunderBin.drvPath}" },
        ],
      }

      ${pkgs.lib.optionalString (producerKind == "storage") ''
        machine.succeed(
          "printf %s "
          + shlex.quote(json.dumps(identity, separators=(",", ":")))
          + " > /var/lib/jaunder/performance/identity.json"
        )
        storage_status, storage_output = machine.execute(
          "perf-producer storage --db ${instance.db} --backend ${backend}"
          + " --manifest /var/lib/jaunder/performance/dataset-manifest-v1.json"
          + " --output /var/lib/jaunder/performance/fragments"
          + " --provisioning-us " + str(setup["provisioning_us"])
          + " --seeding-us " + str(setup["seeding_us"])
          + " --nix-system ${system} --runner-image nixos-vm"
          + " --runner-architecture " + shlex.quote(architecture)
          + " --cpu-model " + shlex.quote(cpu_model)
          + " --database-version ${backendPolicy.package.version}"
          + " --stable-derivation-identity client=${csrWasmBundle.drvPath}"
          + " --stable-derivation-identity producer=${perfProducerBin.drvPath}"
          + " --stable-derivation-identity server=${jaunderBin.drvPath} 2>&1"
        )
        machine.succeed(
          "printf %s "
          + shlex.quote(json.dumps({
            "schema_version": 1,
            "ok": storage_status == 0,
            "detail": storage_output,
          }, separators=(",", ":")))
          + " > /var/lib/jaunder/performance/producer-status-v1.json"
        )
        machine.copy_from_machine("/var/lib/jaunder/performance", "")
      ''}

      ${pkgs.lib.optionalString (producerKind == "browser") ''
        machine.succeed("cp -r ${e2ePackage} /tmp/e2e && chmod -R u+w /tmp/e2e")
        browser_path = machine.succeed(
          "cd /tmp/e2e && PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright-driver.browsers}"
          + " PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1"
          + " ${pkgs.nodejs}/bin/node -e 'const p = require(\"playwright\"); console.log(p.${selectedBrowser}.executablePath())'"
        ).strip()
        identity["browser_version"] = machine.succeed(browser_path + " --version").strip()
        machine.succeed(
          "printf %s "
          + shlex.quote(json.dumps(identity, separators=(",", ":")))
          + " > /var/lib/jaunder/performance/identity.json"
        )
        browser_status, browser_output = machine.execute(
          "cd /tmp/e2e"
          + " && PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright-driver.browsers}"
          + " PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1"
          + ${e2eInstancesEnv instances}
          + " JAUNDER_PERF_MANIFEST_PATH=/var/lib/jaunder/performance/dataset-manifest-v1.json"
          + " JAUNDER_PERF_FRAGMENT_DIR=/var/lib/jaunder/performance/fragments"
          + " JAUNDER_PERF_BACKEND=${backend}"
          + " JAUNDER_PERF_BROWSER=${selectedBrowser}"
          + " JAUNDER_PERF_SETUP_JSON=$(cat /var/lib/jaunder/performance/setup.json)"
          + " JAUNDER_E2E_TRACE_ID=${performanceTraceId}"
          + " JAUNDER_E2E_TRACEPARENT=${performanceTraceParent}"
          + " JAUNDER_E2E_OTLP_HTTP_ENDPOINT=http://127.0.0.1:4318/v1/traces"
          + " JAUNDER_PERF_IDENTITY_JSON=$(cat /var/lib/jaunder/performance/identity.json)"
          + " JAUNDER_PERF_BUILD_MODE=release"
          + " ${pkgs.nodejs}/bin/node node_modules/.bin/playwright test"
          + " tests/browser-performance.measure.spec.ts --config playwright.config.ts --project ${selectedBrowser} --no-deps 2>&1",
          timeout=${toString performanceBrowserTimeout},
        )
        machine.execute("systemctl stop otel-collector.service")
        otel_status, otel_output = machine.execute(
          "test -s /var/lib/jaunder/capture/otel-traces.jsonl"
          + " && install -D /var/lib/jaunder/capture/otel-traces.jsonl"
          + " /var/lib/jaunder/performance/fragments/diagnostics/otel-traces.jsonl 2>&1"
        )
        machine.succeed(
          "mkdir -p /var/lib/jaunder/performance/diagnostics"
          + " && cp -r /tmp/e2e/test-results"
          + " /var/lib/jaunder/performance/diagnostics/playwright-test-results 2>/dev/null || true"
        )
        if browser_status != 0:
          producer_ok = False
          producer_detail = browser_output
        elif otel_status != 0:
          producer_ok = False
          producer_detail = (
            "correlated OTLP trace unavailable (exit %d): %s"
            % (otel_status, otel_output)
          )
        else:
          browser_validation_status, browser_validation_output = machine.execute(
            "perf-producer validate-browser"
            + " --manifest /var/lib/jaunder/performance/dataset-manifest-v1.json"
            + " --input /var/lib/jaunder/performance/fragments/browser-${backend}-${selectedBrowser}-v1.json"
            + " --output /var/lib/jaunder/performance/fragments 2>&1"
          )
          producer_ok = browser_validation_status == 0
          producer_detail = browser_validation_output
        machine.succeed(
          "printf %s "
          + shlex.quote(json.dumps({
            "schema_version": 1,
            "ok": producer_ok,
            "detail": producer_detail,
          }, separators=(",", ":")))
          + " > /var/lib/jaunder/performance/producer-status-v1.json"
        )
        machine.copy_from_machine("/var/lib/jaunder/performance", "")
      ''}
    '';
  };

# Nix owns selection and the producer installable descriptions. `dev perf` consumes
# this ordered list one installable at a time so measurement VMs never overlap.
selectPerformanceProducers =
  {
    freshnessNonce,
    profile,
    backends ? "",
    browsers ? "",
    workload ? "all",
    posts ? "",
    authors ? "",
    revisions ? "",
  }:
  let
    split = value: if value == "" then [ ] else pkgs.lib.splitString "," value;
    requestedBackends = split backends;
    requestedBrowsers = split browsers;
    validBackends = [ "sqlite" "postgres" ];
    validBrowsers = [ "chromium" "firefox" ];
    selectedBackends =
      if requestedBackends == [ ] then
        validBackends
      else
        builtins.filter (value: builtins.elem value requestedBackends) validBackends;
    storage = builtins.elem workload [ "all" "storage" ];
    browser = builtins.elem workload [ "all" "browser" ];
    selectedBrowsers =
      if !browser then
        [ ]
      else if requestedBrowsers == [ ] then
        [ "chromium" ]
      else
        builtins.filter (value: builtins.elem value requestedBrowsers) validBrowsers;
    parseCount = value: if value == "" then null else builtins.fromJSON value;
    countOverrides = {
      posts = parseCount posts;
      authors = parseCount authors;
      revisions = parseCount revisions;
    };
    # The dataset planner's canonical counts and count rules
    # (tools/performance/src/dataset.rs `plan`), restated so a plan the seeder
    # would reject fails here, before any producer VM is built. Drift fails
    # loudly either way: here for a valid plan, in the seeder for an invalid one.
    canonicalCounts = {
      small = { posts = 100; authors = 10; revisions = 500; };
      medium = { posts = 5000; authors = 100; revisions = 25000; };
      large = { posts = 50000; authors = 1000; revisions = 250000; };
    }.${profile};
    counts = builtins.mapAttrs (
      name: value: if value == null then canonicalCounts.${name} else value
    ) countOverrides;
    overridden = builtins.any (value: value != null) (builtins.attrValues countOverrides);
    producer = kind: backend: selectedBrowser:
      let
        derivation = mkPerformanceProducer {
          inherit freshnessNonce profile backend;
          producerKind = kind;
          browser = selectedBrowser;
          inherit (countOverrides) posts authors revisions;
        };
        name =
          "performance-${kind}-${backend}"
          + pkgs.lib.optionalString (selectedBrowser != null) "-${selectedBrowser}";
      in
      {
        inherit name backend;
        inherit (countOverrides) posts authors revisions;
        installable = "${derivation.drvPath}^out";
        identity = derivation.outPath;
        producer = kind;
        browser = selectedBrowser;
      };
    producers = pkgs.lib.concatMap (
      backend:
      (pkgs.lib.optional storage (producer "storage" backend null))
      ++ pkgs.lib.concatMap (
        selectedBrowser: [ (producer "browser" backend selectedBrowser) ]
      ) selectedBrowsers
    ) selectedBackends;
    selection = {
      backends = selectedBackends;
      browsers = selectedBrowsers;
      inherit storage;
      count_overrides = countOverrides;
      browser = browser;
    };
  in
  assert freshnessNonce != "";
  assert builtins.elem profile [ "small" "medium" "large" ];
  assert builtins.elem workload [ "all" "storage" "browser" ];
  assert builtins.all (value: builtins.elem value validBackends) requestedBackends;
  assert builtins.all (value: builtins.elem value validBrowsers) requestedBrowsers;
  assert !(workload == "storage" && requestedBrowsers != [ ]);
  assert builtins.all (
    value: value == null || (builtins.isInt value && value > 0)
  ) (builtins.attrValues countOverrides);
  assert counts.posts - counts.posts / counts.authors * counts.authors == 0;
  assert counts.revisions >= counts.posts;
  assert !overridden || counts.revisions / counts.authors > 50;
  assert selectedBackends != [ ];
  assert !browser || selectedBrowsers != [ ];
  {
    inherit profile selection producers;
  };

# The wasm-coverage producers run the module's own single jaunder.service, with
# no collector, capture or gates, so Playwright's instance map has one entry.
wasmCoverageServer =
  let
    port = 3000;
    db = "sqlite:/var/lib/jaunder/data/jaunder.db";
  in
  {
    inherit port db;
    instancesEnv = e2eInstancesEnv [
      {
        baseUrl = "http://localhost:${toString port}";
        inherit db;
      }
    ];
  };

# Each producer owns one browser and one SQLite VM.  They deliberately are
# separate derivations: evaluating Chromium must neither short-circuit Firefox
# nor share an artifact directory with it.
mkWasmCoverageProducer =
  {
    browser,
    failure ? "",
  }:
  pkgs.testers.nixosTest {
    name = "jaunder-wasm-coverage-${browser}${pkgs.lib.optionalString (failure != "") "-${failure}-failure"}";
    nodes.machine = { lib, ... }: {
      imports = [ self.nixosModules.jaunder ];
      environment.systemPackages = [
        pkgs.sqlite
        testSupportBin
        diagnosticJaunderBin
        coverageSandboxBin
        pkgs.jq
      ];
      services.jaunder.instances.localhost = {
        enable = true;
        name = "jaunder";
        inherit (wasmCoverageServer) db;
        bind = "127.0.0.1:${toString wasmCoverageServer.port}";
      };
      systemd.services.jaunder.wantedBy = lib.mkForce [ ];
      systemd.services.jaunder.preStart = lib.mkForce ''
        ${diagnosticJaunderBin}/bin/jaunder init --db "$JAUNDER_DB" --skip-if-exists
      '';
      systemd.services.jaunder.serviceConfig.ExecStart = lib.mkForce "${diagnosticJaunderBin}/bin/jaunder serve";
    };
    testScript = ''
      machine.start()
      machine.succeed("systemctl start jaunder.service")
      machine.succeed(
        "JAUNDER_WASM_COVERAGE_CSR=${self.packages.${system}.wasm-coverage-csr}"
        + " JAUNDER_WASM_COVERAGE_BROWSER=${browser}"
        + " coverage-sandbox wasm initialize"
      )
      machine.wait_for_unit("jaunder.service", timeout=60)
      machine.wait_for_open_port(${toString wasmCoverageServer.port}, timeout=30)
      machine.succeed("cp -r ${e2ePackage} /tmp/e2e && chmod -R u+w /tmp/e2e")
      if "${failure}" == "early":
        status, output = machine.execute(
          "bash -o pipefail -c '{ printf \"%s\\n\" \"injected early Playwright failure\"; exit 73; } 2>&1 | tee /var/lib/jaunder/wasm-coverage/diagnostics/playwright.log'",
          timeout=300,
        )
      else:
        status, output = machine.execute(
          # The instance map is exported to bash rather than spliced into its
          # single-quoted script, whose quoting the map's own quotes would break.
          ${wasmCoverageServer.instancesEnv}
          + " bash -o pipefail -c 'cd /tmp/e2e"
          + " && PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright-driver.browsers}"
          + " PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1"
          + " FONTCONFIG_FILE=${visualFontConfig}"
          + " JAUNDER_WASM_COVERAGE_INJECT_FAILURE=${failure}"
          + " JAUNDER_WASM_COVERAGE_CSR=${self.packages.${system}.wasm-coverage-csr}"
          + " JAUNDER_WASM_COVERAGE_OUT=/var/lib/jaunder/wasm-coverage"
          + " ${pkgs.nodejs}/bin/node node_modules/.bin/playwright test"
          + " tests/wasm-coverage.spec.ts --config playwright.config.ts --project ${browser}"
          + " 2>&1 | tee /var/lib/jaunder/wasm-coverage/diagnostics/playwright.log'",
          timeout=300,
        )
      print(output)
      # The browser helper writes a v1 result before surfacing any capture
      # failure. If it never started, finalize the initialized sentinel with
      # the retained Playwright output and exact exit status.
      map_status, map_output = machine.execute(
        "JAUNDER_WASM_COVERAGE_CSR=${self.packages.${system}.wasm-coverage-csr}"
        + " JAUNDER_WASM_COVERAGE_INJECT_FAILURE=${failure}"
        + " coverage-sandbox wasm map --site-src ${siteSrc}",
        timeout=120,
      )
      print(map_output)
      machine.succeed(
        "JAUNDER_WASM_COVERAGE_PLAYWRIGHT_EXIT="
        + str(status)
        + " coverage-sandbox wasm finalize"
      )
      if "${failure}" == "early":
        machine.succeed(
          "jq -e '"
          + ".actual_browser == \"not-started\""
          + " and .csr_structural.outcome == \"passed\""
          + " and (.served_module.path | startswith(\"pkg/\"))"
          + " and .artifacts.module.path == (\"module/\" + .served_module.path)"
          + " and .diagnostic_export.outcome == \"failed\""
          + " and .diagnostic_export.blocker == \"Playwright exited with status 73 before coverage capture\""
          + " and .source_mapping.outcome == \"not-run\""
          + " and (.artifacts | keys | sort) == [\"diagnostics\", \"module\"]'"
          + " /var/lib/jaunder/wasm-coverage/status.json"
        )
      machine.succeed("tar czf /tmp/wasm-coverage-${browser}.tar.gz -C /var/lib/jaunder wasm-coverage")
      machine.copy_from_machine("/tmp/wasm-coverage-${browser}.tar.gz", "")
    '';
  };
# These manual timing producers are intentionally separate from the permanent
# coverage evidence producers above. `cacheBuster` is interpolated into the
# derivation name and retained result, so `--impure` invocation entropy changes
# the Nix realization rather than merely a runtime environment variable.
mkWasmCoverageMeasurementProducer =
  {
    browser,
    mode,
    cacheBuster,
  }:
  assert cacheBuster != "";
  pkgs.testers.nixosTest {
    name = "jaunder-wasm-coverage-measure-${browser}-${mode}-${cacheBuster}";
    nodes.machine = { lib, ... }: {
      imports = [ self.nixosModules.jaunder ];
      environment.systemPackages = [ pkgs.sqlite testSupportBin pkgs.python3 ];
      services.jaunder.instances.localhost = {
        enable = true;
        name = "jaunder";
        inherit (wasmCoverageServer) db;
        bind = "127.0.0.1:${toString wasmCoverageServer.port}";
      };
      systemd.services.jaunder.wantedBy = lib.mkForce [ ];
      systemd.services.jaunder.preStart = lib.mkForce ''
        ${if mode == "baseline" then diagnosticBaselineJaunderBin else diagnosticJaunderBin}/bin/jaunder init --db "$JAUNDER_DB" --skip-if-exists
      '';
      systemd.services.jaunder.serviceConfig.ExecStart = lib.mkForce "${if mode == "baseline" then diagnosticBaselineJaunderBin else diagnosticJaunderBin}/bin/jaunder serve";
    };
    testScript = ''
      machine.start()
      machine.succeed("systemctl start jaunder.service")
      machine.wait_for_unit("jaunder.service", timeout=60)
      machine.wait_for_open_port(${toString wasmCoverageServer.port}, timeout=30)
      machine.succeed("cp -r ${e2ePackage} /tmp/e2e && chmod -R u+w /tmp/e2e && mkdir -p /var/lib/jaunder/wasm-coverage")
      status, output = machine.execute(
        "cd /tmp/e2e"
        + " && PLAYWRIGHT_BROWSERS_PATH=${pkgs.playwright-driver.browsers}"
        + " PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD=1"
        + ${wasmCoverageServer.instancesEnv}
        + " FONTCONFIG_FILE=${visualFontConfig}"
        + " JAUNDER_WASM_COVERAGE_OUT=/var/lib/jaunder/wasm-coverage"
        + " JAUNDER_WASM_COVERAGE_CSR=${if mode == "baseline" then diagnosticBaselineCsrWasmBundle else diagnosticCsrWasmBundle}"
        + " JAUNDER_WASM_COVERAGE_CACHE_BUSTER=${cacheBuster}"
        + " JAUNDER_WASM_COVERAGE_MODE=${mode}"
        + " ${pkgs.nodejs}/bin/node node_modules/.bin/playwright test"
        + " tests/wasm-coverage-measure.spec.ts --config playwright.config.ts --project ${browser}",
        timeout=300,
      )
      assert status == 0, output
      machine.succeed("test -s /var/lib/jaunder/wasm-coverage/measurement.json")
      machine.succeed("tar czf /tmp/wasm-coverage-measure-${browser}-${mode}.tar.gz -C /var/lib/jaunder/wasm-coverage measurement.json")
      machine.copy_from_machine("/tmp/wasm-coverage-measure-${browser}-${mode}.tar.gz", "")
    '';
  };
  measurementCacheBuster = builtins.getEnv "JAUNDER_WASM_COVERAGE_CACHE_BUSTER";

  # Evaluates a container configuration of `modules` with the given raw
  # `services.jaunder` options.
  mkJaunderConfiguration = modules: jaunder:
    nixpkgs.lib.nixosSystem {
      inherit system;
      modules = modules ++ [
        ({ ... }: {
          boot.isContainer = true;
          system.stateVersion = "26.05";
          services.jaunder = jaunder;
        })
      ];
    };
  evaluationSucceeds = configuration: (builtins.tryEval configuration.config.system.build.toplevel.drvPath).success;
  mkMinimalConfiguration = mkJaunderConfiguration [ self.nixosModules.jaunder ];
  minimalEvaluationSucceeds = jaunder: evaluationSucceeds (mkMinimalConfiguration jaunder);
  rawStackEvaluationSucceeds = jaunder: evaluationSucceeds (mkJaunderConfiguration [ self.nixosModules.jaunder-stack ] jaunder);
  mkStackConfiguration = stack: mkJaunderConfiguration [ self.nixosModules.jaunder-stack ] { inherit stack; };
  stackEvaluationSucceeds = stack: evaluationSucceeds (mkStackConfiguration stack);
  stackEvaluationFails = stack: !(stackEvaluationSucceeds stack);
  # The production deployment (tendentious-nix) after its documented change.
  productionShapeStack = mkJaunderConfiguration [
    self.nixosModules.jaunder-stack
    ({ lib, ... }: {
      services.caddy.virtualHosts."jaunder.example.test".extraConfig = lib.mkAfter ''
        @nonAtomPub not path /atompub/*
        encode @nonAtomPub zstd gzip
      '';
    })
  ] {
    instances."jaunder.example.test".name = "jaunder";
    stack = {
      instances."jaunder.example.test".enable = true;
      observability.hostName = null;
    };
  };
  emptyStack = mkStackConfiguration { };
  twoInstanceStack = mkStackConfiguration {
    instances."alpha.example.test".enable = true;
    instances."beta.example.test" = { enable = true; database = "postgresql"; };
  };
  sqliteInstance = sqliteStack.config.services.jaunder.instances."jaunder.example.test";
  sqliteUnit = sqliteStack.config.systemd.services.jaunder-jaunder-example-test;
  validStackBasicAuth = {
    username = "operator";
    passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ";
  };
  sixtyThreeCharacterDnsLabel = builtins.concatStringsSep "" (builtins.genList (_: "a") 63);
  invalidDnsHostNames = [
    "https://jaunder.example.test"
    "jaunder.example.test:443"
    "*.jaunder.example.test"
    "jaunder example.test"
    "jaunder\nexample.test"
    "jaunder..example.test"
    ".jaunder.example.test"
    "jaunder.example.test."
    "-jaunder.example.test"
    "jaunder-.example.test"
    "${builtins.concatStringsSep "" (builtins.genList (_: "a") 64)}.example.test"
    "${sixtyThreeCharacterDnsLabel}.${sixtyThreeCharacterDnsLabel}.${sixtyThreeCharacterDnsLabel}.${sixtyThreeCharacterDnsLabel}"
  ];
  invalidApplicationHostStack = mkStackConfiguration {
    instances."https://jaunder.example.test".enable = true;
  };
  invalidObservabilityHostStack = mkStackConfiguration {
    instances."jaunder.example.test".enable = true;
    observability = {
      hostName = "https://observe.example.test";
      basicAuth = validStackBasicAuth;
    };
  };
  caseNormalizedHostStack = mkStackConfiguration {
    instances."Jaunder.Example.Test".enable = true;
    observability = {
      hostName = "Observe.Example.Test";
      basicAuth = validStackBasicAuth;
    };
  };
  sqliteStack = mkStackConfiguration {
    instances."jaunder.example.test".enable = true;
  };
  postgresStack = mkStackConfiguration {
    instances."jaunder.example.test" = { enable = true; database = "postgresql"; };
  };
  postgresFixtureModule =
    { pkgs, ... }:
    {
      # This separate fixture module owns the host's PostgreSQL package and
      # global policy. The stack must merge with it at ordinary priority.
      services.postgresql = {
        package = pkgs.postgresql_16;
        settings.log_min_duration_statement = 4242;
        authentication = "local all all peer";
        ensureDatabases = [ "unrelated" ];
        ensureUsers = [
          {
            name = "unrelated";
            ensureDBOwnership = true;
          }
        ];
      };
    };
  postgresFixtureStack = nixpkgs.lib.nixosSystem {
    inherit system;
    modules = [
      self.nixosModules.jaunder-stack
      postgresFixtureModule
      ({ ... }: {
        system.stateVersion = "26.05";
        services.jaunder.stack.instances."jaunder.example.test" = {
          enable = true;
          database = "postgresql";
        };
      })
    ];
  };
  bcryptStack = mkStackConfiguration {
    instances."jaunder.example.test".enable = true;
    observability = {
      hostName = "observe.example.test";
      basicAuth = {
        username = "operator";
        passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ";
      };
    };
  };
  argon2idStack = mkStackConfiguration {
    instances."jaunder.example.test".enable = true;
    observability = {
      hostName = "observe.example.test";
      basicAuth = {
        username = "operator";
        passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQ$YWJjZGVmZ2hpams";
      };
    };
  };
  runtimeAuthStackOptions = {
    instances."jaunder.example.test".enable = true;
    observability = {
      hostName = "observe.example.test";
      basicAuth.credentialsFile = "/run/secrets/observability-users";
    };
  };
  runtimeAuthStack = mkStackConfiguration runtimeAuthStackOptions;
  literalPercentAuthStack = mkStackConfiguration (pkgs.lib.recursiveUpdate runtimeAuthStackOptions {
    observability.basicAuth.credentialsFile = "/run/secrets/users%n";
  });
  unsupportedRuntimeAuthStack = mkJaunderConfiguration [
    self.nixosModules.jaunder-stack
    {
      # Only the version the module reads changes, so no new source is needed.
      systemd.package = pkgs.systemd.overrideAttrs (_: {
        version = "259";
        __intentionallyOverridingVersion = true;
      });
    }
  ] { stack = runtimeAuthStackOptions; };
  nativeRetentionOverrideStack = nixpkgs.lib.nixosSystem {
    inherit system;
    modules = [
      self.nixosModules.jaunder-stack
      ({ ... }: {
        system.stateVersion = "26.05";
        services.jaunder.stack.instances."jaunder.example.test".enable = true;
        services.victoriametrics.retentionPeriod = "14d";
        services.victorialogs.extraOptions = [ "-retentionPeriod=14d" ];
        services.victoriatraces.retentionPeriod = "30d";
      })
    ];
  };
  minimalModule = mkMinimalConfiguration { };
  minimalEnabledModule = mkMinimalConfiguration {
    instances."Blog.Example.Test".enable = true;
  };
  minimalEnabledUnit = minimalEnabledModule.config.systemd.services.jaunder-blog-example-test;
  minimalTrustedProxyModule = mkMinimalConfiguration {
    instances."blog.example.test" = {
      enable = true;
      trustedProxies = [ "192.0.2.10" "2001:db8::/32" ];
    };
  };
  minimalTcpModule = mkMinimalConfiguration {
    instances."blog.example.test" = {
      enable = true;
      bind = "127.0.0.1:3000";
    };
  };
  minimalTrustedProxyTypeFails = !minimalEvaluationSucceeds {
    instances."blog.example.test" = {
      enable = true;
      trustedProxies = [ 1 ];
    };
  };
  tunedCollectorStacks = map (stack: {
    base = stack;
    tuned = stack.extendModules {
      modules = [ {
        services.opentelemetry-collector.settings.processors.batch.timeout = "2s";
      } ];
    };
  }) [ sqliteStack postgresStack ];
  collectorPolicy = builtins.fromJSON (builtins.readFile (pkgs.buildPackages.runCommand "jaunder-otel-policy.json" { } ''
    ${pkgs.buildPackages.yq-go}/bin/yq -p=yaml -o=json ${./otel-processors.yaml} > "$out"
  ''));

  jaunderStackModuleCheck =
    assert stackEvaluationSucceeds runtimeAuthStackOptions;
    assert stackEvaluationSucceeds (pkgs.lib.recursiveUpdate runtimeAuthStackOptions { observability.basicAuth.credentialsFileAlgorithm = "argon2id"; });
    assert !(builtins.tryEval unsupportedRuntimeAuthStack.config.system.build.toplevel.drvPath).success;
    assert (builtins.tryEval (unsupportedRuntimeAuthStack.extendModules {
      modules = [ ({ lib, ... }: {
        services.jaunder.stack.observability.basicAuth = validStackBasicAuth // { credentialsFile = lib.mkForce null; };
      }) ];
    }).config.system.build.toplevel.drvPath).success;
    assert stackEvaluationFails (pkgs.lib.recursiveUpdate runtimeAuthStackOptions { observability.basicAuth.credentialsFileAlgorithm = "scrypt"; });
    assert stackEvaluationFails (pkgs.lib.recursiveUpdate runtimeAuthStackOptions { observability.basicAuth.username = "operator"; });
    assert stackEvaluationFails (pkgs.lib.recursiveUpdate runtimeAuthStackOptions { observability.basicAuth.passwordHash = validStackBasicAuth.passwordHash; });
    assert runtimeAuthStack.config.systemd.services.caddy.serviceConfig.LoadCredential == [ "jaunder-observability:/run/secrets/observability-users" ];
    assert runtimeAuthStack.config.systemd.services.caddy.serviceConfig.RefreshOnReload == "credentials";
    assert !(runtimeAuthStack.config.systemd.services.caddy.serviceConfig ? LogNamespace);
    assert !(runtimeAuthStack.config.systemd.services.caddy.serviceConfig ? ExecStartPre);
    assert runtimeAuthStack.config.systemd.services.caddy.serviceConfig.ExecReload == [ "" "${pkgs.lib.getExe pkgs.caddy} reload --config /etc/caddy/caddy_config --adapter caddyfile --force" ];
    assert literalPercentAuthStack.config.services.jaunder.stack.observability.basicAuth.credentialsFile == "/run/secrets/users%n";
    assert literalPercentAuthStack.config.systemd.services.caddy.serviceConfig.LoadCredential == [ "jaunder-observability:/run/secrets/users%%n" ];
    assert pkgs.lib.hasInfix "import {$CREDENTIALS_DIRECTORY}/jaunder-observability" runtimeAuthStack.config.services.caddy.virtualHosts."observe.example.test".extraConfig;
    assert runtimeAuthStack.config.services.jaunder.stack.observability.basicAuth.username == "";
    assert pkgs.lib.hasInfix "basic_auth bcrypt" (mkStackConfiguration {
      instances."jaunder.example.test".enable = true;
      observability = { hostName = "observe.example.test"; basicAuth = validStackBasicAuth // { credentialsFileAlgorithm = "argon2id"; }; };
    }).config.services.caddy.virtualHosts."observe.example.test".extraConfig;
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth.username = "operator"; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth.passwordHash = validStackBasicAuth.passwordHash; }; };
    assert stackEvaluationFails (pkgs.lib.recursiveUpdate runtimeAuthStackOptions { observability.basicAuth = validStackBasicAuth; });
    assert builtins.all (credentialsFile: stackEvaluationFails (pkgs.lib.recursiveUpdate runtimeAuthStackOptions { observability.basicAuth = { inherit credentialsFile; }; })) [ "" "relative" "/run/secrets/*" ./checks.nix ];
    assert sqliteInstance.bind == "unix:/run/jaunder/jaunder-jaunder-example-test/jaunder.sock";
    assert sqliteInstance.prod;
    assert sqliteInstance.db == "sqlite:/var/lib/jaunder-jaunder-example-test/data/jaunder.db";
    assert sqliteInstance.socketGroup == "caddy";
    assert sqliteStack.config.systemd.tmpfiles.settings."10-jaunder-sockets"."/run/jaunder/jaunder-jaunder-example-test".d.group == "caddy";
    assert sqliteInstance.trustedProxies == [ "unix" ];
    assert sqliteUnit.environment.JAUNDER_TRUSTED_PROXIES == "unix";
    assert sqliteUnit.environment.OTEL_RESOURCE_ATTRIBUTES == "service.instance.id=jaunder-jaunder-example-test";
    assert pkgs.lib.hasInfix "reverse_proxy unix//run/jaunder/jaunder-jaunder-example-test/jaunder.sock {" sqliteStack.config.services.caddy.virtualHosts."jaunder.example.test".extraConfig;
    # An empty stack deploys nothing: no instance, Caddy or stores.
    assert !emptyStack.config.services.caddy.enable && !emptyStack.config.services.victorialogs.enable;
    assert emptyStack.config.services.jaunder.instances == { };
    # Removed single-instance options fail with a pointer to the new shape.
    assert builtins.all (jaunder: !minimalEvaluationSucceeds jaunder) [ { enable = true; } { package = pkgs.hello; } { bind = "127.0.0.1:3000"; } { db = "sqlite:./data/jaunder.db"; } { prod = true; } { trustedProxies = [ ]; } ];
    assert builtins.all (stack: !rawStackEvaluationSucceeds { inherit stack; }) [ { enable = true; } { hostName = "jaunder.example.test"; } { database = "sqlite"; } ];
    # Minimal module: one unit per enabled instance, named from its host.
    assert minimalModule.config.services.jaunder.instances == { };
    assert minimalEnabledModule.config.users.users.jaunder-blog-example-test.home == "/var/lib/jaunder-blog-example-test";
    assert minimalEnabledModule.config.users.users.jaunder-blog-example-test.group == "jaunder-blog-example-test";
    assert minimalEnabledUnit.environment.JAUNDER_BIND == "unix:/run/jaunder/jaunder-blog-example-test/jaunder.sock";
    assert !(minimalEnabledUnit.environment ? JAUNDER_TRUSTED_PROXIES);
    assert !(minimalEnabledUnit.environment ? OTEL_RESOURCE_ATTRIBUTES);
    assert { inherit (minimalEnabledUnit.serviceConfig) User Group StateDirectory StateDirectoryMode UMask TimeoutStopSec; }
      == { User = "jaunder-blog-example-test"; Group = "jaunder-blog-example-test"; StateDirectory = "jaunder-blog-example-test"; StateDirectoryMode = "0700"; UMask = "0007"; TimeoutStopSec = "15min"; };
    assert pkgs.lib.mapAttrs (_: rule: { inherit (rule.d) mode user group; }) minimalEnabledModule.config.systemd.tmpfiles.settings."10-jaunder-sockets" == {
      "/run/jaunder" = { mode = "0755"; user = "root"; group = "root"; };
      "/run/jaunder/jaunder-blog-example-test" = { mode = "2750"; user = "jaunder-blog-example-test"; group = "jaunder-blog-example-test"; };
    };
    assert minimalTcpModule.config.systemd.tmpfiles.settings."10-jaunder-sockets" == { };
    assert minimalTcpModule.config.systemd.services.jaunder-blog-example-test.environment.JAUNDER_BIND == "127.0.0.1:3000";
    assert minimalTrustedProxyModule.config.systemd.services.jaunder-blog-example-test.environment.JAUNDER_TRUSTED_PROXIES == "192.0.2.10,2001:db8::/32";
    assert minimalTrustedProxyTypeFails;
    # A disabled instance deploys nothing.
    assert !((mkMinimalConfiguration { instances."blog.example.test" = { }; }).config.users.users ? jaunder-blog-example-test);
    # Names: valid system user names of at most 31 characters, distinct.
    assert minimalEvaluationSucceeds { instances."a.example.test" = { enable = true; name = "jaunder-01234567890123456789012"; }; };
    assert !minimalEvaluationSucceeds { instances."a.example.test" = { enable = true; name = "jaunder-012345678901234567890123"; }; };
    assert !minimalEvaluationSucceeds { instances."a-very-long-blog-host.example.test".enable = true; };
    assert minimalEvaluationSucceeds { instances."a-very-long-blog-host.example.test" = { enable = true; name = "jaunder-long"; }; };
    assert !minimalEvaluationSucceeds { instances."a.example.test" = { enable = true; name = "Jaunder"; }; };
    assert !minimalEvaluationSucceeds { instances = { "a.example.test" = { enable = true; name = "jaunder"; }; "b.example.test" = { enable = true; name = "jaunder"; }; }; };
    assert !minimalEvaluationSucceeds { instances."jaunder..example.test".enable = true; };
    # Production shape keeps today's user, unit, state and database.
    assert productionShapeStack.config.users.users.jaunder.home == "/var/lib/jaunder";
    assert productionShapeStack.config.users.users.jaunder.group == "jaunder";
    assert productionShapeStack.config.systemd.services.jaunder.serviceConfig.StateDirectory == "jaunder";
    assert productionShapeStack.config.systemd.services.jaunder.serviceConfig.User == "jaunder";
    assert productionShapeStack.config.systemd.services.jaunder.environment.JAUNDER_DB == "sqlite:/var/lib/jaunder/data/jaunder.db";
    assert (builtins.tryEval productionShapeStack.config.system.build.toplevel.drvPath).success;
    # Two instances: own users, units, sockets, databases and vhosts.
    assert builtins.all (name: twoInstanceStack.config.users.users ? ${name} && twoInstanceStack.config.systemd.services ? ${name}) [ "jaunder-alpha-example-test" "jaunder-beta-example-test" ];
    assert twoInstanceStack.config.systemd.services.jaunder-alpha-example-test.environment.JAUNDER_DB == "sqlite:/var/lib/jaunder-alpha-example-test/data/jaunder.db";
    assert twoInstanceStack.config.systemd.services.jaunder-beta-example-test.environment.JAUNDER_DB == "postgresql://jaunder-beta-example-test@localhost/jaunder-beta-example-test?host=/run/postgresql";
    assert builtins.elem "postgresql.target" twoInstanceStack.config.systemd.services.jaunder-beta-example-test.requires;
    assert !(builtins.elem "postgresql.target" (twoInstanceStack.config.systemd.services.jaunder-alpha-example-test.requires or [ ]));
    assert twoInstanceStack.config.services.postgresql.ensureDatabases == [ "jaunder-beta-example-test" ];
    assert pkgs.lib.hasInfix "reverse_proxy unix//run/jaunder/jaunder-beta-example-test/jaunder.sock {" twoInstanceStack.config.services.caddy.virtualHosts."beta.example.test".extraConfig;
    assert twoInstanceStack.config.services.opentelemetry-collector.settings.receivers."file_log/caddy".include
      == map (name: "/var/log/caddy/${name}") [ "caddy.log" "access-alpha.example.test.log" "access-beta.example.test.log" ];
    assert (builtins.tryEval twoInstanceStack.config.system.build.toplevel.drvPath).success;
    # Stack host names are unique after case folding, distinct from the
    # observability host, and keep the default socket bind.
    assert stackEvaluationSucceeds { instances = { "a.example.test".enable = true; "b.example.test".enable = true; }; };
    assert !rawStackEvaluationSucceeds {
      instances."A.example.test".name = "jaunder-upper";
      stack.instances = { "a.example.test".enable = true; "A.example.test".enable = true; };
    };
    assert stackEvaluationFails { instances = { "jaunder.example.test".enable = true; "observe.example.test".enable = true; }; observability = { hostName = "Observe.Example.Test"; basicAuth = validStackBasicAuth; }; };
    assert !rawStackEvaluationSucceeds {
      instances."jaunder.example.test".bind = "127.0.0.1:3000";
      stack.instances."jaunder.example.test".enable = true;
    };
    # #2029: every E2E server instance (#2076) keeps span-queue headroom under
    # host load. Every lane shares mkE2eCheck's node module, so one two-worker
    # lane represents them all; the module's own unit stays masked.
    assert builtins.all (index: (builtins.head (builtins.attrValues e2eGateChecks)).nodes.machine.systemd.services."jaunder-${toString index}".environment.OTEL_BSP_MAX_QUEUE_SIZE == "16384") [ 0 1 ];
    assert !(builtins.head (builtins.attrValues e2eGateChecks)).nodes.machine.systemd.services.jaunder.enable;
    assert postgresStack.config.services.jaunder.instances."jaunder.example.test".db == "postgresql://jaunder-jaunder-example-test@localhost/jaunder-jaunder-example-test?host=/run/postgresql";
    assert postgresStack.config.services.postgresql.enable;
    assert postgresStack.config.services.postgresql.ensureDatabases == [ "jaunder-jaunder-example-test" ];
    assert postgresFixtureStack.config.services.postgresql.package == pkgs.postgresql_16;
    assert !postgresFixtureStack.config.services.postgresql.enableTCPIP;
    assert postgresFixtureStack.config.services.postgresql.settings.listen_addresses == "localhost";
    assert postgresFixtureStack.config.services.postgresql.settings.log_min_duration_statement == 4242;
    assert postgresFixtureStack.config.networking.firewall.allowedTCPPorts == [ 80 443 ];
    assert sqliteStack.config.networking.firewall.allowedTCPPorts == [ 80 443 ];
    assert sqliteStack.config.services.victoriametrics.listenAddress == "127.0.0.1:8428";
    assert sqliteStack.config.services.victorialogs.listenAddress == "127.0.0.1:9428";
    assert sqliteStack.config.services.victoriatraces.listenAddress == "127.0.0.1:10428";
    assert sqliteStack.config.services.victoriametrics.extraOptions == [ "-http.pathPrefix=/metrics" "-opentelemetry.usePrometheusNaming" ];
    assert sqliteStack.config.services.victorialogs.extraOptions == [ "-http.pathPrefix=/logs" ];
    # Metrics and logs omit retention CLI arguments, retaining their native one-month and seven-day defaults.
    assert sqliteStack.config.services.victoriametrics.retentionPeriod == null;
    assert sqliteStack.config.services.victoriatraces.retentionPeriod == "7d";
    assert sqliteStack.config.services.victoriatraces.extraOptions == [ "-http.pathPrefix=/traces" ];
    assert nativeRetentionOverrideStack.config.services.victoriametrics.retentionPeriod == "14d";
    assert builtins.any (option: option == "-retentionPeriod=14d") nativeRetentionOverrideStack.config.services.victorialogs.extraOptions;
    assert nativeRetentionOverrideStack.config.services.victoriatraces.retentionPeriod == "30d";
    assert sqliteStack.config.services.opentelemetry-collector.package == pkgs.opentelemetry-collector-contrib;
    assert sqliteStack.config.systemd.services.opentelemetry-collector.serviceConfig.DynamicUser;
    assert builtins.all (stack:
      let
        settings = stack.config.services.opentelemetry-collector.settings;
        service = stack.config.systemd.services.opentelemetry-collector.serviceConfig;
      in
      service.DynamicUser
      && stack.config.services.opentelemetry-collector.validateConfigFile
      && stack.config.services.opentelemetry-collector.configFile == null
      && service.ExecStart == "${pkgs.opentelemetry-collector-contrib}/bin/otelcol-contrib --config=file:${stack.config.system.build.opentelemetryCollectorConfig}"
      && builtins.attrNames settings == [ "exporters" "extensions" "processors" "receivers" "service" ]
      && service.SupplementaryGroups == [ "caddy" ]
      && builtins.attrNames settings.receivers == [ "file_log/caddy" "otlp" ]
      && settings.receivers."file_log/caddy".include == [ "/var/log/caddy/caddy.log" "/var/log/caddy/access-jaunder.example.test.log" ]
      && settings.receivers."file_log/caddy".storage == "file_storage"
      && !(settings.receivers."file_log/caddy" ? start_at)
      && settings.extensions.file_storage == {
        directory = "/var/lib/opentelemetry-collector/file_storage";
        create_directory = true;
      }
      && settings.service.extensions == [ "file_storage" ]
      && settings.service.pipelines."logs/caddy" == {
        receivers = [ "file_log/caddy" ];
        exporters = [ "otlphttp/caddy" ];
      }
      && settings.exporters."otlphttp/caddy" == {
        logs_endpoint = "http://127.0.0.1:9428/logs/insert/opentelemetry/v1/logs";
        sending_queue.storage = "file_storage";
        retry_on_failure.max_elapsed_time = 0;
      }
      && settings.receivers.otlp.protocols.grpc.endpoint == "127.0.0.1:4317"
      && settings.receivers.otlp.protocols.http.endpoint == "127.0.0.1:4318"
      && settings.processors == (collectorPolicy.processors // { batch = { }; })
      && settings.service.pipelines.logs == {
        receivers = [ "otlp" ];
        processors = [ "transform/jaunder_privacy" "batch" ];
        exporters = [ "otlphttp/victorialogs" ];
      }
      && settings.service.pipelines.traces == {
        receivers = [ "otlp" ];
        processors = [ "transform/jaunder_privacy" "batch" ];
        exporters = [ "otlphttp/victoriatraces" ];
      }
      && settings.service.pipelines.metrics == {
        receivers = [ "otlp" ];
        processors = [ "batch" ];
        exporters = [ "otlphttp/victoriametrics" ];
      }
      && settings.exporters."otlphttp/victoriametrics" == {
        metrics_endpoint = "http://127.0.0.1:8428/metrics/opentelemetry/v1/metrics";
      }
      && stack.config.services.victoriametrics.extraOptions == [ "-http.pathPrefix=/metrics" "-opentelemetry.usePrometheusNaming" ]
      && builtins.attrNames settings.exporters == [ "otlphttp/caddy" "otlphttp/victorialogs" "otlphttp/victoriametrics" "otlphttp/victoriatraces" ]
      && builtins.attrNames settings.service.pipelines == [ "logs" "logs/caddy" "metrics" "traces" ]
    ) [ sqliteStack postgresStack ];
    assert builtins.all (pair:
      let
        base = pair.base.config.services.opentelemetry-collector.settings;
        tuned = pair.tuned.config.services.opentelemetry-collector;
      in
      tuned.settings == pkgs.lib.recursiveUpdate base { processors.batch.timeout = "2s"; }
      && tuned.configFile == null
      && tuned.validateConfigFile
    ) tunedCollectorStacks;
    assert sqliteStack.config.services.opentelemetry-collector.settings.exporters."otlphttp/victoriametrics".metrics_endpoint == "http://127.0.0.1:8428/metrics/opentelemetry/v1/metrics";
    assert sqliteStack.config.services.opentelemetry-collector.settings.exporters."otlphttp/victoriatraces".traces_endpoint == "http://127.0.0.1:10428/traces/insert/opentelemetry/v1/traces";
    assert sqliteStack.config.services.opentelemetry-collector.settings.exporters."otlphttp/victorialogs".logs_endpoint == "http://127.0.0.1:9428/logs/insert/opentelemetry/v1/logs";
    assert builtins.hasAttr "jaunder.example.test" bcryptStack.config.services.caddy.virtualHosts;
    assert builtins.hasAttr "observe.example.test" bcryptStack.config.services.caddy.virtualHosts;
    # Caddy logs reach VictoriaLogs only through its JSON files and the Collector.
    assert builtins.all (stack:
      !(stack.config.systemd.services.caddy.serviceConfig ? LogNamespace)
      && !stack.config.services.journald.upload.enable
    ) [ sqliteStack bcryptStack ];
    assert builtins.all (logger:
      builtins.all (line: pkgs.lib.hasInfix line logger.format) [ "output file /var/log/caddy/${logger.file} {" "mode 0640" "format json" ]
      && !(pkgs.lib.hasInfix "stdout" logger.format)
    ) ([
      { file = "caddy.log"; format = bcryptStack.config.services.caddy.logFormat; }
    ] ++ map (host: { file = "access-${host}.log"; format = bcryptStack.config.services.caddy.virtualHosts.${host}.logFormat; }) [ "jaunder.example.test" "observe.example.test" ]);
    assert pkgs.lib.hasInfix "level ERROR" bcryptStack.config.services.caddy.logFormat;
    # Each managed vhost has exactly one access logger: the NixOS logFormat one.
    assert builtins.all (host: !(pkgs.lib.hasInfix "log {" bcryptStack.config.services.caddy.virtualHosts.${host}.extraConfig)) [ "jaunder.example.test" "observe.example.test" ];
    assert bcryptStack.config.services.opentelemetry-collector.settings.receivers."file_log/caddy".include
      == map (name: "/var/log/caddy/${name}") [ "caddy.log" "access-jaunder.example.test.log" "access-observe.example.test.log" ];
    assert
      let
        rules = bcryptStack.config.systemd.tmpfiles.settings."10-jaunder-caddy-logs";
        shipped = bcryptStack.config.services.opentelemetry-collector.settings.receivers."file_log/caddy".include;
      in
      builtins.attrNames rules == builtins.sort builtins.lessThan shipped
      && builtins.all (path: builtins.attrNames rules.${path} == [ "z" ] && { inherit (rules.${path}.z) mode user group; } == { mode = "0640"; user = "caddy"; group = "caddy"; }) shipped;
    assert pkgs.lib.hasInfix "reverse_proxy unix//run/jaunder/jaunder-jaunder-example-test/jaunder.sock" bcryptStack.config.services.caddy.virtualHosts."jaunder.example.test".extraConfig;
    assert pkgs.lib.hasInfix "header_up -Forwarded" bcryptStack.config.services.caddy.virtualHosts."jaunder.example.test".extraConfig;
    assert pkgs.lib.hasInfix "operator $2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ" bcryptStack.config.services.caddy.virtualHosts."observe.example.test".extraConfig;
    assert builtins.any (v: pkgs.lib.hasInfix "basic_auth bcrypt" v.extraConfig) (builtins.attrValues bcryptStack.config.services.caddy.virtualHosts);
    assert builtins.any (v: pkgs.lib.hasInfix "basic_auth argon2id" v.extraConfig) (builtins.attrValues argon2idStack.config.services.caddy.virtualHosts);
    assert builtins.hasAttr "jaunder.example.test" caseNormalizedHostStack.config.services.caddy.virtualHosts;
    assert builtins.hasAttr "observe.example.test" caseNormalizedHostStack.config.services.caddy.virtualHosts;
    assert !(builtins.hasAttr "Jaunder.Example.Test" caseNormalizedHostStack.config.services.caddy.virtualHosts);
    assert !(builtins.hasAttr "https://jaunder.example.test" invalidApplicationHostStack.config.services.caddy.virtualHosts);
    assert !(builtins.hasAttr "https://observe.example.test" invalidObservabilityHostStack.config.services.caddy.virtualHosts);
    assert stackEvaluationSucceeds { instances."ordinary.example.test".enable = true; };
    assert stackEvaluationSucceeds { instances."jaunder.example.test".enable = true; };
    assert stackEvaluationSucceeds { instances."jaunder.example.test" = { enable = true; database = "postgresql"; }; };
    assert stackEvaluationSucceeds { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationSucceeds { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$2a$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationSucceeds { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQ$YWJjZGVmZ2hpams"; }; }; };
    assert stackEvaluationFails { instances." ".enable = true; };
    assert builtins.all (hostName: stackEvaluationFails { instances.${hostName}.enable = true; }) invalidDnsHostNames;
    assert builtins.all (hostName: stackEvaluationFails {
      instances."jaunder.example.test".enable = true;
      observability = { inherit hostName; basicAuth = validStackBasicAuth; };
    }) invalidDnsHostNames;
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability.hostName = " "; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability.hostName = "observe.example.test"; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = " "; passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator name"; passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator}"; passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator\nreverse_proxy"; passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "jaunder.example.test"; basicAuth = { username = "operator"; passwordHash = "$2b$12$abcdefghijklmnopqrstuuV4qg5bR1uRgYBzO8pu0h1rlaL8fQ2gQ"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "JAUNDER.EXAMPLE.TEST"; basicAuth = validStackBasicAuth; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = " "; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "plaintext"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$2b$12$too-short"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQ"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c2FsdA$YWJjZGVmZ2hpams"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQ$YWJj"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHR$YWJjZGVmZ2hpams"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$argon2id$v=19$m=65536,t=3,p=4$c29tZXNhbHQ$YWJjZGVmZ2hpamt"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test".enable = true; observability = { hostName = "observe.example.test"; basicAuth = { username = "operator"; passwordHash = "$scrypt$ln=16,r=8,p=1$c2FsdA$aGFzaA"; }; }; };
    assert stackEvaluationFails { instances."jaunder.example.test" = { enable = true; database = "mysql"; }; };
    assert !(builtins.hasAttr "stack" minimalModule.options.services.jaunder);
    pkgs.runCommand "jaunder-stack-module" { } ''
      touch $out
    '';
  # Real SQLx producer, isolated from the package's cheap-kdf dev-dependencies.
  sqlxQueryDiagnostics = craneLib.buildPackage (
    hostArgs
    // {
      inherit cargoArtifacts;
      pname = "sqlx-query-diagnostics";
      cargoExtraArgs = "-p test-support --bin sqlx-query-diagnostics --features sqlx-query-diagnostics";
      doCheck = false;
      installPhaseCommand = ''
        mkdir -p "$out/bin"
        cp target/release/sqlx-query-diagnostics "$out/bin/"
      '';
      nativeBuildInputs = hostArgs.nativeBuildInputs ++ [ pkgs.patchelf ];
      postFixup = ''
        patchelf --add-rpath "${
          pkgs.lib.makeLibraryPath [
            pkgs.openssl
            pkgs.dav1d
          ]
        }" "$out/bin/sqlx-query-diagnostics"
      '';
    }
  );
  mkJaunderStackVmCheck =
    {
      checkName,
      passwordHash,
      captureSignals ? false,
      persistSignals ? false,
      database ? "sqlite",
      runtimeCredentials ? false,
      runtimeAlgorithm ? "bcrypt",
    }:
    pkgs.testers.nixosTest {
      name = checkName;
      globalTimeout = 600;
      nodes = { machine =
        { lib, pkgs, ... }:
        {
          imports = [ self.nixosModules.jaunder-stack ] ++ lib.optional (database == "postgresql") postgresFixtureModule;
          virtualisation.memorySize = 2048;
          boot.loader.grub.devices = [ "nodev" ];
          environment.systemPackages = [
            pkgs.curl
            pkgs.gnugrep
            pkgs.gawk
            pkgs.iproute2
            pkgs.jq
            pkgs.procps
          ] ++ lib.optional captureSignals sqlxQueryDiagnostics
            ++ lib.optional runtimeCredentials pkgs.util-linux ++ lib.optionals (database == "postgresql") [
            pkgs.iptables
            pkgs.postgresql_16
          ];
          # The production shape: the instance keeps the `jaunder` name.
          services.jaunder.instances."jaunder.stack.test".name = "jaunder";
          services.jaunder.stack = {
            instances."jaunder.stack.test" = {
              enable = true;
              inherit database;
            };
            observability = {
              hostName = "observe.stack.test";
              basicAuth = if runtimeCredentials then {
                credentialsFile = if runtimeAlgorithm == "bcrypt" then "/run/observability-source/users%n" else "/run/observability-source/users";
                credentialsFileAlgorithm = runtimeAlgorithm;
              } else {
                username = "operator";
                inherit passwordHash;
              };
            };
          };
          systemd.services.stack-test-credentials = lib.mkIf runtimeCredentials {
            before = [ "caddy.service" ];
            requiredBy = [ "caddy.service" ];
            serviceConfig = { Type = "oneshot"; RemainAfterExit = true; };
            script = ''
              set -eu
              install -d -m 0700 /run/observability-source
              ${pkgs.openssl}/bin/openssl rand -hex 16 > /run/observability-source/username
              ${pkgs.openssl}/bin/openssl rand -hex 24 > /run/observability-source/password
              ${pkgs.caddy}/bin/caddy hash-password --algorithm ${runtimeAlgorithm} < /run/observability-source/password > /run/observability-source/hash
              printf '%s %s\n' "$(cat /run/observability-source/username)" "$(cat /run/observability-source/hash)" > /run/observability-source/users.next
              mv /run/observability-source/users.next /run/observability-source/users
              ${lib.optionalString (runtimeAlgorithm == "bcrypt") ''
                # Only this literal source alias exists; specifier expansion cannot find another users filename.
                ln -s users /run/observability-source/users%n
              ''}
              printf '%s:%s' "$(cat /run/observability-source/username)" "$(cat /run/observability-source/password)" > /run/observability-source/curl-auth
              chmod 0600 /run/observability-source/*
            '';
          };
          # Public ACME is an operator contract. The VM has no public DNS, so
          # only this test replaces it with Caddy's deterministic local CA.
          services.caddy.virtualHosts."jaunder.stack.test".extraConfig = lib.mkAfter ''
            tls internal
            header Set-Cookie "issue1850-file-set-cookie-secret"
          '';
          services.caddy.virtualHosts."observe.stack.test".extraConfig = lib.mkAfter ''
            tls internal
            header Set-Cookie "issue1850-file-set-cookie-secret"
          '';
          # Local disablement cannot suppress native stack signals.
          systemd.services.jaunder.environment.RUST_LOG = "off";
          system.stateVersion = "26.05";
        };
      } // pkgs.lib.optionalAttrs (runtimeCredentials && runtimeAlgorithm == "argon2id") {
        inline = { lib, pkgs, ... }: {
          imports = [ self.nixosModules.jaunder-stack ];
          virtualisation.memorySize = 2048;
          environment.systemPackages = [ pkgs.curl ];
          services.jaunder.stack = {
            instances."jaunder.stack.test".enable = true;
            observability = {
              hostName = "observe.stack.test";
              basicAuth = { username = "operator"; inherit passwordHash; };
            };
          };
          services.caddy.virtualHosts."jaunder.stack.test".extraConfig = lib.mkAfter "tls internal";
          services.caddy.virtualHosts."observe.stack.test".extraConfig = lib.mkAfter "tls internal";
          system.stateVersion = "26.05";
        };
      };
      testScript = ''
        import json
        ${pkgs.lib.optionalString captureSignals "import shlex"}
        ${pkgs.lib.optionalString captureSignals ''
        import urllib.parse
        ''}
        curl_options = "--connect-timeout 5 --max-time 20"

        def caddy_status(path, credentials=""):
          return machine.succeed(
            "curl " + curl_options + " -ksS -o /dev/null -w '%{http_code}'"
            + " --resolve observe.stack.test:443:127.0.0.1"
            + credentials
            + " https://observe.stack.test" + path
          )

        def curl_json(command):
          status, output = machine.execute(command)
          assert status == 0, "request failed: %s\n%s" % (command, output)
          try:
            return json.loads(output)
          except json.JSONDecodeError as error:
            raise AssertionError("invalid JSON from %s: %s\n%s" % (command, error, output)) from error

        auth_option = ${if runtimeCredentials then ''" -u \"$(cat /run/observability-source/curl-auth)\""'' else ''" -u operator:stack-password"''}

        def assert_ingress():
          for path in ["/metrics/", "/logs/", "/traces/", "/unmatched", "/metrics/api/v1/query?query=up", "/logs/select/logsql/query?query=uri:*", "/traces/select/jaeger/api/services"]:
            assert caddy_status(path) == "401", "unauthenticated ingress unexpectedly allowed %s" % path
            assert caddy_status(path, " -u wrong:wrong") == "401", path
          for path in [
            "/metrics/",
            "/metrics/api/v1/query?query=jaunder_db_pool_max",
            "/logs/",
            "/logs/select/logsql/query?query=uri:*",
            "/traces/",
            "/traces/select/jaeger/api/services",
          ]:
            assert caddy_status(path, auth_option) == "200", path
          assert caddy_status("/unmatched", auth_option) == "200"

        def assert_local_uis():
          for port, prefix in [(8428, "metrics"), (9428, "logs"), (10428, "traces")]:
            machine.succeed("curl " + curl_options + " -fsS http://127.0.0.1:%d/%s/ > /dev/null" % (port, prefix))

        def wait_for_stack_ready():
          for unit in [
            "caddy.service",
            "jaunder.service",
            "opentelemetry-collector.service",
            "victoriametrics.service",
            "victorialogs.service",
            "victoriatraces.service",
          ]:
            machine.wait_for_unit(unit, timeout=90)
          for port in [80, 443, 4317, 4318, 8428, 9428, 10428]:
            machine.wait_for_open_port(port, timeout=60)
          machine.wait_until_succeeds("test -S /run/jaunder/jaunder/jaunder.sock", timeout=60)

        def assert_listener_contract():
          listeners = machine.succeed("ss -ltnpH").splitlines()

          def port(local_address):
            return int(local_address.rsplit(":", 1)[1])

          def loopback(local_address):
            return local_address.startswith("127.") or local_address.startswith("[::1]")

          # Jaunder listens only on its Unix socket, which only Caddy can open.
          assert not [row for row in listeners if "jaunder" in row], "Jaunder has a TCP listener:\n%s" % "\n".join(listeners)
          assert machine.succeed("stat -c %U:%G:%a /run/jaunder/jaunder/jaunder.sock").strip() == "jaunder:caddy:770"

          loopback_ports = [4317, 4318, 8428, 9428, 10428]
          for expected_port in loopback_ports:
            rows = [row for row in listeners if port(row.split()[3]) == expected_port]
            assert rows, "no listener found for required loopback port %d" % expected_port
            exposed = [row for row in rows if not loopback(row.split()[3])]
            assert not exposed, "non-loopback listener on port %d:\n%s" % (expected_port, "\n".join(exposed))

          non_loopback = [row for row in listeners if not loopback(row.split()[3])]
          unexpected = [
            row for row in non_loopback
            if port(row.split()[3]) not in [80, 443] or "caddy" not in row
          ]
          assert not unexpected, "unexpected non-loopback TCP listeners:\n%s" % "\n".join(unexpected)
          for caddy_port in [80, 443]:
            rows = [row for row in non_loopback if port(row.split()[3]) == caddy_port]
            assert rows, "no non-loopback Caddy listener found on port %d" % caddy_port

        def log_records(command):
          status, output = machine.execute(command)
          assert status == 0, "log query failed: %s\n%s" % (command, output)
          try:
            return [json.loads(line) for line in output.splitlines() if line]
          except json.JSONDecodeError as error:
            raise AssertionError("invalid VictoriaLogs record: %s\n%s" % (error, output)) from error

        machine.start(allow_reboot=True)
        wait_for_stack_ready()

        ${pkgs.lib.optionalString runtimeCredentials ''
        machine.succeed("systemctl --version | grep -E '^systemd 261 .*261\\.2'")
        def assert_native_copy():
          pid = machine.succeed("systemctl show --value -p MainPID caddy").strip()
          assert machine.succeed("readlink /proc/" + pid + "/exe").strip() == "${pkgs.lib.getExe pkgs.caddy}"
          assert machine.succeed("ps -o user=,group= -p " + pid).split() == ["caddy", "caddy"]
          machine.succeed("tr '\\0' '\\n' < /proc/" + pid + "/environ | grep -Fx CREDENTIALS_DIRECTORY=/run/credentials/caddy.service")
          machine.succeed("nsenter -t " + pid + " -m -- findmnt -T /run/credentials/caddy.service/jaunder-observability -n -o OPTIONS | grep -E '(^|,)ro(,|$)'")
          machine.succeed("nsenter -t " + pid + " -m -- runuser -u caddy -- test -r /run/credentials/caddy.service/jaunder-observability")
          machine.succeed("nsenter -t " + pid + " -m -- runuser -u caddy -- test ! -w /run/credentials/caddy.service/jaunder-observability")
          machine.succeed("nsenter -t " + pid + " -m -- runuser -u nobody -- test ! -r /run/credentials/caddy.service/jaunder-observability")
        assert_native_copy()
        ${pkgs.lib.optionalString (runtimeAlgorithm == "bcrypt") ''
        machine.succeed("test -L /run/observability-source/users%n; test ! -e /run/observability-source/userscaddy.service")
        ''}
        machine.succeed("runuser -u nobody -- test ! -r /run/observability-source/users")
        machine.succeed("runuser -u caddy -- test ! -r /run/observability-source/users")
        hardening = machine.succeed("systemctl show caddy -p NoNewPrivileges -p PrivateDevices -p ProtectHome").splitlines()
        assert set(hardening) == {"NoNewPrivileges=yes", "PrivateDevices=yes", "ProtectHome=yes"}
        # Synthetic secret values are generated in the guest, never part of the fixture/store.
        machine.succeed("grep -Fq 'import {$CREDENTIALS_DIRECTORY}/jaunder-observability' /etc/caddy/caddy_config")
        machine.succeed("! grep -Fq -f /run/observability-source/username /etc/caddy/caddy_config; ! grep -Fq -f /run/observability-source/hash /etc/caddy/caddy_config")
        machine.succeed("systemctl cat caddy > /tmp/caddy-unit; ! grep -Fq -f /run/observability-source/username /tmp/caddy-unit; ! grep -Fq -f /run/observability-source/hash /tmp/caddy-unit")
        machine.succeed("find /nix/store -maxdepth 3 -type f \\( -name Caddyfile -o -path '*unit-caddy.service*' -o -name caddy -o -name '*stack-test-credentials-start' \\) -print > /tmp/auth-store-files; test -s /tmp/auth-store-files; while read -r file; do if grep -qF -f /run/observability-source/username \"$file\"; then exit 1; else test $? = 1; fi; done < /tmp/auth-store-files")
        machine.succeed("while read -r file; do if grep -qF -f /run/observability-source/hash \"$file\"; then exit 1; else test $? = 1; fi; done < /tmp/auth-store-files")
        ''}

        ${pkgs.lib.optionalString (database == "postgresql") ''
          # PostgreSQL cold-boots with the stack. Its native readiness target
          # must complete before Jaunder's peer-authenticated initialization.
          machine.wait_for_unit("postgresql.service", timeout=90)
          machine.succeed("systemctl is-active postgresql.target")
          machine.succeed(
            "systemctl show --property After --value jaunder.service"
            + " | tr ' ' '\\n' | grep -Fx postgresql.target"
          )
          machine.succeed(
            "systemctl show --property Requires --value jaunder.service"
            + " | tr ' ' '\\n' | grep -Fx postgresql.target"
          )
          machine.succeed(
            "pid=$(systemctl show --property MainPID --value jaunder.service)"
            + "; tr '\\0' '\\n' < /proc/$pid/environ"
            + " | grep -Fx 'JAUNDER_DB=postgresql://jaunder@localhost/jaunder?host=/run/postgresql'"
          )
          machine.succeed(
            "test -S /run/postgresql/.s.PGSQL.5432"
            + " && ss -ltnH | awk '$4 ~ /:5432$/ && $4 !~ /^127\\./ && $4 !~ /^::1:/ && $4 !~ /^\\[::1\\]/ { exit 1 }'"
          )
          machine.succeed(
            "runuser -u postgres -- psql -d postgres -Atqc 'SHOW server_version_num'"
            + " | grep -Ex '16[0-9]{4}'"
          )
          machine.succeed(
            "test \"$(runuser -u postgres -- psql -d postgres -Atqc 'SHOW listen_addresses')\" = \"localhost\""
            + " && runuser -u postgres -- psql -d postgres -Atqc 'SHOW log_min_duration_statement'"
            + " | grep -Fx '4242ms'"
          )
          machine.succeed(
            "runuser -u jaunder -- psql -h /run/postgresql -d jaunder -Atqc "
            + shlex.quote("SELECT current_user = 'jaunder' AND current_database() = 'jaunder'")
            + " | grep -Fx t"
          )
          machine.succeed(
            "runuser -u postgres -- psql -d postgres -Atqc "
            + shlex.quote("SELECT datdba::regrole = 'jaunder'::regrole FROM pg_database WHERE datname = 'jaunder'")
            + " | grep -Fx t"
          )
          role_password_status, role_password = machine.execute(
            "runuser -u postgres -- psql -d postgres -Atqc "
            + shlex.quote("SELECT rolcanlogin, rolpassword IS NULL FROM pg_authid WHERE rolname = 'jaunder'")
          )
          assert role_password_status == 0 and role_password.strip() == "t|t", (
            "jaunder role is not a passwordless login role: %s" % role_password
          )
          table_ownership_status, table_ownership = machine.execute(
            "runuser -u jaunder -- psql -h /run/postgresql -d jaunder -Atqc "
            + shlex.quote("SELECT count(*), coalesce(bool_and(tableowner = 'jaunder'), false) FROM pg_tables WHERE schemaname = 'public'")
          )
          assert table_ownership_status == 0 and table_ownership.strip() != "0|f" and table_ownership.strip().endswith("|t"), (
            "application tables are not owned by jaunder: %s" % table_ownership
          )
          machine.succeed(
            "runuser -u postgres -- psql -d postgres -Atqc "
            + shlex.quote("SELECT datdba::regrole = 'unrelated'::regrole FROM pg_database WHERE datname = 'unrelated'")
            + " | grep -Fx t"
          )
          machine.succeed(
            "runuser -u postgres -- psql -d postgres -Atqc "
            + shlex.quote("SELECT rolcanlogin FROM pg_roles WHERE rolname = 'unrelated'")
            + " | grep -Fx t"
          )
          machine.succeed(
            "hba=$(runuser -u postgres -- psql -d postgres -Atqc 'SHOW hba_file')"
            + "; grep -Eq '^local[[:space:]]+all[[:space:]]+all[[:space:]]+peer$' \"$hba\""
            + "; ! grep -Eq '^[[:space:]]*host[[:space:]]' \"$hba\""
            + "; pid=$(systemctl show --property MainPID --value jaunder.service)"
            + "; ! tr '\\0' '\\n' < /proc/$pid/environ | grep -Eq '^JAUNDER_DB_PASSWORD(=|_)'"
            + "; ! tr '\\0' '\\n' < /proc/$pid/environ | grep -Eqi 'password='"
          )
          machine.succeed(
            "test \"$(iptables -S nixos-fw | awk '$1 == \"-A\" && $2 == \"nixos-fw\" && $3 == \"-p\" && $4 == \"tcp\" && $5 == \"-m\" && $6 == \"tcp\" && $7 == \"--dport\" { print $8 }' | sort -n | paste -sd, -)\" = \"80,443\""
          )
        ''}

        # The application request crosses the public Caddy seam, rather than
        # reaching Jaunder's loopback listener directly.
        machine.succeed(
          "curl " + curl_options + " -ksSf --resolve jaunder.stack.test:443:127.0.0.1"
          + " https://jaunder.stack.test/ > /dev/null"
        )
        assert_local_uis()
        assert_ingress()
        ${pkgs.lib.optionalString runtimeCredentials ''
        file_app_marker = "issue1850-file-credentials-app"
        file_obs_marker = "issue1850-file-credentials-observability"
        machine.succeed(
          "curl " + curl_options + " -ksSf --resolve jaunder.stack.test:443:127.0.0.1 "
          + "https://jaunder.stack.test/?proof=" + file_app_marker
          + " -H 'Cookie: issue1850-file-cookie-secret'"
          + " -H 'Authorization: issue1850-file-auth-secret'"
          + " -H 'Proxy-Authorization: issue1850-file-proxy-secret' > /dev/null"
        )
        machine.succeed(
          "curl " + curl_options + " -ksSf --resolve observe.stack.test:443:127.0.0.1"
          + auth_option + " https://observe.stack.test/metrics/?proof=" + file_obs_marker
          + " -H 'Cookie: issue1850-file-cookie-secret'"
          + " -H 'Proxy-Authorization: issue1850-file-proxy-secret' > /dev/null"
        )
        # Caddy access records reach VictoriaLogs as separate fields.
        caddy_store_query = "curl -fsSG --data-urlencode 'query=service.name:caddy' http://127.0.0.1:9428/logs/select/logsql/query"
        def caddy_stored(marker):
          return [record for record in log_records(caddy_store_query) if marker in record.get("request.uri", "")]
        for marker in [file_app_marker, file_obs_marker]:
          machine.wait_until_succeeds(caddy_store_query + " | grep -F " + marker, timeout=120)
          stored = caddy_stored(marker)
          assert len(stored) == 1, (marker, stored)
          stored_record = stored[0]
          assert stored_record["_msg"] == "handled request", stored_record
          for header in ["Cookie", "Authorization", "Proxy-Authorization"]:
            assert json.loads(stored_record["request.headers." + header]) == ["REDACTED"], (header, stored_record)
          assert json.loads(stored_record["resp_headers.Set-Cookie"]) == ["REDACTED"], stored_record
          for secret in [
            "issue1850-file-cookie-secret", "issue1850-file-auth-secret",
            "issue1850-file-proxy-secret", "issue1850-file-set-cookie-secret",
          ]:
            assert secret not in json.dumps(stored_record), stored_record
        previous_pid = machine.succeed("systemctl show --value -p MainPID caddy").strip()
        # An unrelated shared-Caddy site is applied by the ordinary reload, without restarting.
        machine.succeed("cp /etc/caddy/caddy_config /tmp/reloaded-caddy; printf '\\nhttps://shared.stack.test {\\n tls internal\\n respond shared\\n}\\n' >> /tmp/reloaded-caddy; mv /tmp/reloaded-caddy /etc/caddy/caddy_config")
        machine.succeed("systemctl reload caddy")
        machine.wait_until_succeeds("curl " + curl_options + " -ksSf --resolve shared.stack.test:443:127.0.0.1 https://shared.stack.test/ | grep -Fx shared", timeout=30)
        assert previous_pid == machine.succeed("systemctl show --value -p MainPID caddy").strip()
        assert_native_copy()
        # The focused native-journal VM proves Caddy reload-message routing; this
        # credential fixture owns request-visible reload/rotation behavior.
        assert_ingress()
        machine.succeed("curl " + curl_options + " -ksSf --resolve jaunder.stack.test:443:127.0.0.1 https://jaunder.stack.test/ > /dev/null")
        ''}

        ${pkgs.lib.optionalString runtimeCredentials ''
        source = "/run/observability-source/"
        machine.succeed("cp " + source + "users " + source + "good-users")
        machine.succeed("install -d /run/systemd/system/caddy.service.d; printf '[Service]\\nRestart=no\\n' > /run/systemd/system/caddy.service.d/zz-test-restart.conf; systemctl daemon-reload")

        def restore_source():
          machine.succeed("rm -f " + source + "users; cp " + source + "good-users " + source + "users; chmod 0600 " + source + "users")

        def assert_deny_all():
          for path in ["/metrics/", "/metrics/api/v1/query?query=up", "/logs/", "/logs/select/logsql/query?query=uri:*", "/traces/", "/traces/select/jaeger/api/services", "/unmatched"]:
            for credentials in ["", " -u wrong:wrong", auth_option]:
              assert caddy_status(path, credentials) == "401", path

        with subtest("native empty accounts activate deny-all and recover"):
          original_pid = machine.succeed("systemctl show --value -p MainPID caddy").strip()
          machine.succeed("truncate -s 0 " + source + "users; systemctl reload caddy")
          assert original_pid == machine.succeed("systemctl show --value -p MainPID caddy").strip()
          assert_deny_all()
          machine.succeed("systemctl restart caddy")
          assert_native_copy()
          assert_deny_all()
          restore_source()
          machine.succeed("systemctl reload caddy")
          assert_ingress()

        # A genuine root-manager read error, not mode bits that root can bypass; syntax fixture contains no hash.
        for label, corrupt in [
          ("missing", "rm " + source + "users"),
          ("manager-read-error", "rm " + source + "users; ln -s /proc/1/mem " + source + "users"),
          ("native-syntax", "printf 'operator-without-hash\\n' > " + source + "users"),
        ]:
          with subtest("native activation failure and recovery: " + label):
            original_pid = machine.succeed("systemctl show --value -p MainPID caddy").strip()
            machine.succeed(corrupt)
            status, output = machine.execute("systemctl reload caddy")
            assert status != 0, label
            machine.succeed("systemctl is-active caddy")
            assert original_pid == machine.succeed("systemctl show --value -p MainPID caddy").strip()
            assert_ingress()
            restore_source()
            machine.succeed("systemctl reload caddy")
            assert original_pid == machine.succeed("systemctl show --value -p MainPID caddy").strip()
            assert_ingress()
            machine.succeed(corrupt)
            machine.succeed("systemctl stop caddy")
            status, output = machine.execute("systemctl start caddy")
            assert status != 0, label
            status, output = machine.execute("curl " + curl_options + " -ksS --resolve observe.stack.test:443:127.0.0.1 https://observe.stack.test/metrics/ > /dev/null")
            assert status != 0, "unexpected listener after failed startup: " + label
            restore_source()
            machine.succeed("systemctl reset-failed caddy; systemctl start caddy")
            assert_ingress()
        original_pid = machine.succeed("systemctl show --value -p MainPID caddy").strip()

        # Same username, new password and hash; source replacement alone is not activation.
        for operation in ["reload", "restart"]:
          with subtest("credential rotation by " + operation):
            machine.succeed("cp " + source + "curl-auth " + source + "old-auth; ${pkgs.openssl}/bin/openssl rand -hex 24 > " + source + "password")
            machine.succeed("${pkgs.caddy}/bin/caddy hash-password --algorithm ${runtimeAlgorithm} < " + source + "password > " + source + "hash; printf '%s %s\\n' \"$(cat " + source + "username)\" \"$(cat " + source + "hash)\" > " + source + "users.next; chmod 0600 " + source + "users.next; mv " + source + "users.next " + source + "users")
            machine.succeed("printf '%s:%s' \"$(cat " + source + "username)\" \"$(cat " + source + "password)\" > " + source + "curl-auth")
            old_option = " -u \"$(cat " + source + "old-auth)\""
            assert caddy_status("/metrics/", old_option) == "200"
            assert caddy_status("/metrics/", auth_option) == "401"
            machine.succeed("systemctl " + operation + " caddy")
            if operation == "reload":
              assert original_pid == machine.succeed("systemctl show --value -p MainPID caddy").strip()
            for path in ["/metrics/", "/metrics/api/v1/query?query=up", "/logs/", "/logs/select/logsql/query?query=uri:*", "/traces/", "/traces/select/jaeger/api/services", "/unmatched"]:
              assert caddy_status(path, old_option) == "401", path
            assert_ingress()
            rotation_marker = "issue1850-credential-rotation-" + operation
            machine.succeed(
              "curl " + curl_options + " -ksSf --resolve observe.stack.test:443:127.0.0.1"
              + auth_option + " https://observe.stack.test/metrics/?proof=" + rotation_marker
              + " > /dev/null"
            )
            # Caddy's access log keeps shipping across the credential reload/restart.
            machine.wait_until_succeeds(caddy_store_query + " | grep -F " + rotation_marker, timeout=120)
            store_matches = caddy_stored(rotation_marker)
            assert len(store_matches) == 1 and store_matches[0]["_msg"] == "handled request", store_matches
        machine.succeed("rm /run/systemd/system/caddy.service.d/zz-test-restart.conf; systemctl daemon-reload")
        ''}

        ${pkgs.lib.optionalString (runtimeCredentials && runtimeAlgorithm == "argon2id") ''
        inline.start()
        for unit in ["caddy", "victoriametrics", "victorialogs", "victoriatraces"]:
          inline.wait_for_unit(unit)
        inline.wait_for_open_port(443)
        for path in ["/metrics/", "/metrics/api/v1/query?query=up", "/logs/", "/logs/select/logsql/query?query=uri:*", "/traces/", "/traces/select/jaeger/api/services", "/unmatched"]:
          base = "curl " + curl_options + " -ksS -o /dev/null -w '%{http_code}' --resolve observe.stack.test:443:127.0.0.1"
          for option, expected in [("", "401"), (" -u wrong:wrong", "401"), (" -u operator:stack-password", "200")]:
            assert inline.succeed(base + option + " https://observe.stack.test" + path) == expected
        inline.succeed("systemctl reload caddy")
        inline.shutdown()
        ''}

        assert_listener_contract()
        collector_pid = machine.succeed(
          "systemctl show --value --property MainPID opentelemetry-collector.service"
        ).strip()
        machine.succeed("test \"%s\" -gt 0" % collector_pid)
        machine.succeed("test \"$(ps -o uid= -p %s | tr -d ' ')\" != 0" % collector_pid)
        machine.succeed(
          "journal_gid=$(getent group systemd-journal | cut -d: -f3)"
          + "; ! grep -Eq \"^Groups:.*(^|[[:space:]])$journal_gid([[:space:]]|$)\""
          + " /proc/%s/status" % collector_pid
        )
        # Caddy's group (for its log files) is the Collector's only extra group.
        machine.succeed(
          "test \"$(systemctl show --property SupplementaryGroups --value opentelemetry-collector.service)\" = caddy"
        )

        ${pkgs.lib.optionalString captureSignals ''
          fixture = json.loads(machine.succeed(
            "runuser -u jaunder -- env JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT=http://127.0.0.1:4317"
            + " OTEL_SERVICE_NAME=sqlx-real-query-fixture sqlx-query-diagnostics "
            + shlex.quote("${
              if database == "postgresql" then
                "postgresql://jaunder@localhost/jaunder?host=/run/postgresql"
              else
                "sqlite::memory:"
            }")
          ))
          assert [execution["values"] for execution in fixture["executions"]] == [[1], [1815, 1816], [1], [1815, 1816]], fixture
          sqlx_command = (
            "curl " + curl_options + " -fsSG"
            + " --data-urlencode " + shlex.quote('query=scope.name:"sqlx::query" service.name:"sqlx-real-query-fixture" | limit 10000')
            + " http://127.0.0.1:9428/logs/select/logsql/query"
          )
          originals = [original for original in fixture["originals"]
            if original["fields"].get("summary") in ["SELECT 1", "SELECT 1815 AS synthetic_sqlx_query_diagnostics …"]]
          assert len(originals) == 4, fixture
          stored_sqlx = []
          for _ in range(120):
            stored_sqlx = [record for record in log_records(sqlx_command)
              if record.get("summary") in ["SELECT 1", "SELECT 1815 AS synthetic_sqlx_query_diagnostics …"]]
            if len(stored_sqlx) >= 4:
              break
            machine.sleep(1)
          assert len(stored_sqlx) == 4, stored_sqlx
          for original in originals:
            fields = original["fields"]
            candidates = [record for record in stored_sqlx
              if record.get("summary") == fields["summary"]
              and record.get("severity_text") == original["severity_text"]]
            assert len(candidates) == 1, (original, candidates)
            record = candidates[0]
            expected_body = fields.get("message") or fields["db.statement"] or fields["summary"]
            assert record["_msg"] == expected_body, (original, record)
            assert record["severity_number"] == original["severity_number"], record
            for key in ["summary", "db.statement", "rows_affected", "rows_returned", "elapsed", "elapsed_secs", "slow_threshold"]:
              if key in fields:
                # Empty attributes carry no diagnostic data; VictoriaLogs omits them.
                if fields[key] == "":
                  continue
                assert key in record, (key, original, record)
                if key == "elapsed_secs":
                  assert float(record[key]) == fields[key], (original, record)
                else:
                  assert record[key] == str(fields[key]), (key, original, record)
              else:
                assert key not in record, (key, record)
            assert isinstance(fields["elapsed_secs"], float), original
            assert isinstance(fields["elapsed"], str) and fields["elapsed"], original
            assert fields["rows_returned"] == (1 if fields["summary"] == "SELECT 1" else 2), original
            assert isinstance(fields["rows_affected"], int), original
            assert fields["rows_affected"] == (${
              if database == "postgresql" then ''fields["rows_returned"]'' else "0"
            }), original
            for key in ["trace_id", "span_id"]:
              assert record.get(key, "") == (original[key] or ""), (original, record)
            if original["severity_text"] == "WARN":
              assert fields["message"] == "slow statement: execution time exceeded alert threshold", original
              assert fields["slow_threshold"] == "0ns", original
            if fields["summary"] == "SELECT 1":
              assert fields["db.statement"] == "", original
            else:
              assert fields["db.statement"] == "\n\n" + fixture["executions"][1]["query"] + "\n", original
          print("real SQLx diagnostic proof: " + json.dumps({"emitted": fixture, "stored": stored_sqlx}, sort_keys=True))
          import importlib.util
          edge_spec = importlib.util.spec_from_file_location("sqlx_query_diagnostics", "${./sqlx_query_diagnostics.py}")
          assert edge_spec is not None and edge_spec.loader is not None
          edge_proof = importlib.util.module_from_spec(edge_spec)
          edge_spec.loader.exec_module(edge_proof)
          edge_proof.assert_policy_edges(machine, curl_options)
          trace_id = "0123456789abcdef0123456789abcdef"
          request_id = "jaunder-stack-telemetry-request"
          authorization = "Bearer jaunder-stack-fake-authorization-credential"
          cookie = "session=jaunder-stack-fake-cookie-credential"
          telemetry_uri = "/atompub/nonexistent/posts"
          status, output = machine.execute(
            "curl " + curl_options + " -ksS -o /dev/null -w '%{http_code}'"
            + " --resolve jaunder.stack.test:443:127.0.0.1"
            + " -H " + shlex.quote("traceparent: 00-" + trace_id + "-0123456789abcdef-01")
            + " -H " + shlex.quote("x-request-id: " + request_id)
            + " -H " + shlex.quote("authorization: " + authorization)
            + " -H " + shlex.quote("cookie: " + cookie)
            + " https://jaunder.stack.test" + telemetry_uri
          )
          assert status == 0 and output == "401", "telemetry request did not return 401:\n%s" % output

          metric_command = (
            "curl " + curl_options + " -fsSG"
            + " --data-urlencode " + shlex.quote('query=jaunder_atompub_requests_total{op="collection_get",result="client_error"}')
            + " http://127.0.0.1:8428/metrics/api/v1/query"
          )
          metric_sample = None
          for _ in range(120):
            candidate = curl_json(metric_command)
            results = candidate.get("data", {}).get("result", [])
            if candidate.get("status") == "success" and len(results) == 1:
              metric_sample = results[0]
              break
            machine.sleep(1)
          assert metric_sample is not None, "driven AtomPub metric never appeared before reboot"
          metric_identity = metric_sample["metric"]
          metric_value = metric_sample["value"]
          assert all(metric_identity.get(label) == value for label, value in {
            "__name__": "jaunder_atompub_requests_total",
            "op": "collection_get",
            "result": "client_error",
          }.items()), "unexpected driven metric identity: %s" % metric_identity
          assert len(metric_value) == 2, "metric sample lacks timestamp/value: %s" % metric_sample

          log_command = (
            "curl " + curl_options + " -fsSG --data-urlencode 'query=* | limit 10000'"
            + " http://127.0.0.1:9428/logs/select/logsql/query"
          )
          def response_logs(records):
            return [record for record in records
              if record.get("scope.name") == "tower_http::trace::on_response"
              and record.get("trace_id") == trace_id]

          target_log = None
          for _ in range(120):
            records = log_records(log_command)
            matching = response_logs(records)
            if matching:
              assert len(matching) == 1, "duplicate response ingestion: %s" % matching
              target_log = matching[0]
              break
            machine.sleep(1)
          assert target_log is not None, "driven native response log never appeared before reboot; records for the driven trace:\n%s" % [record for record in records if record.get("trace_id") == trace_id]
          assert "_time" in target_log, "native response log lacks a timestamp: %s" % target_log
          assert target_log.get("_msg") == "finished processing request", target_log
          assert target_log.get("severity_text") == "INFO", target_log
          assert target_log.get("severity_number") == "9", target_log
          assert target_log.get("status") == "401", target_log
          assert target_log.get("trace_id") == trace_id, target_log
          response_span_id = target_log.get("span_id")
          assert isinstance(response_span_id, str) and len(response_span_id) == 16, target_log
          assert int(response_span_id, 16) != 0, target_log
          target_log_identity = json.dumps(target_log, sort_keys=True, separators=(",", ":"))
          assert request_id not in target_log_identity, "request header marker reached VictoriaLogs: %s" % target_log
          for credential in [authorization, cookie]:
            assert credential not in target_log_identity, "request credential reached VictoriaLogs: %s" % target_log
          for field in ["jaunder.target", "jaunder.request.uri", "jaunder.request.headers", "headers", "response_headers", "authorization", "cookie", "span", "spans", "error.span_trace"]:
            assert field not in target_log, "excluded field reached VictoriaLogs: %s" % target_log
          assert "error.span_trace" not in target_log_identity, "raw span stack reached VictoriaLogs"
          assert "panicked at" not in target_log_identity, target_log
          journal = machine.succeed("journalctl -u jaunder.service --no-pager")
          assert "finished processing request" not in journal, "ordinary logs mirrored to journal"
          assert "panicked at" not in journal, "server panic in journal"

          trace_command = (
            "curl " + curl_options + " -fsS http://127.0.0.1:10428/traces/select/jaeger/api/traces/"
            + urllib.parse.quote(trace_id, safe="")
          )
          trace_payload = None
          for _ in range(120):
            candidate = curl_json(trace_command)
            if any(trace.get("traceID") == trace_id for trace in candidate.get("data", [])):
              trace_payload = candidate
              break
            machine.sleep(1)
          assert trace_payload is not None, "driven trace ID %s never appeared before reboot" % trace_id
          trace_payload_identity = json.dumps(trace_payload, sort_keys=True, separators=(",", ":"))
          for credential in [authorization, cookie, request_id]:
            assert credential not in trace_payload_identity, "request credential/header reached VictoriaTraces: %s" % trace_payload
          response_spans = [span
            for trace in trace_payload.get("data", []) if trace.get("traceID") == trace_id
            for span in trace.get("spans", []) if span.get("spanID") == response_span_id]
          assert len(response_spans) == 1, "log span does not link to exactly one stored span: %s" % trace_payload
          response_span = response_spans[0]
          assert response_span.get("operationName") == "request", response_span
          response_tags = {tag["key"]: tag.get("value") for tag in response_span.get("tags", [])}
          assert response_tags.get("uri") == telemetry_uri, response_span
          assert response_tags.get("method") == "GET", response_span
          assert any(reference.get("refType") == "CHILD_OF"
            and reference.get("traceID") == trace_id
            and reference.get("spanID") == "0123456789abcdef"
            for reference in response_span.get("references", [])), response_span
          # The exact stored span, not a timestamp approximation, supplies the request path.
          print("native telemetry proof: " + json.dumps({
            "log": target_log,
            "trace": trace_payload,
            "metric": metric_sample,
            "application_exec_start": machine.succeed("systemctl show --value -p ExecStart jaunder.service").strip(),
            "collector_exec_start": machine.succeed("systemctl show --value -p ExecStart opentelemetry-collector.service").strip(),
          }, sort_keys=True))
          # Re-query after all signals arrive to catch a second ingestion path.
          assert len(response_logs(log_records(log_command))) == 1, "duplicate native/journal ingestion"

          ${pkgs.lib.optionalString persistSignals ''
          machine.reboot()
          wait_for_stack_ready()
          machine.succeed(
            "curl " + curl_options + " -ksSf --resolve jaunder.stack.test:443:127.0.0.1"
            + " https://jaunder.stack.test/ > /dev/null"
          )
          assert_local_uis()
          assert_ingress()
          assert_listener_contract()

          metric_at_capture_time = curl_json(
            "curl " + curl_options + " -fsSG"
            + " --data-urlencode " + shlex.quote('query=jaunder_atompub_requests_total{op="collection_get",result="client_error"}')
            + " --data-urlencode " + shlex.quote("time=" + str(metric_value[0]))
            + " http://127.0.0.1:8428/metrics/api/v1/query"
          )
          persisted_metrics = metric_at_capture_time.get("data", {}).get("result", [])
          assert any(
            result.get("metric") == metric_identity and result.get("value") == metric_value
            for result in persisted_metrics
          ), "driven pre-reboot metric sample is absent at its captured timestamp"

          persisted_logs = log_records(log_command)
          assert len(response_logs(persisted_logs)) == 1, "duplicate persisted response ingestion"
          assert any(
            json.dumps(record, sort_keys=True, separators=(",", ":")) == target_log_identity
            for record in persisted_logs
          ), "exact driven pre-reboot response log is absent"

          trace_payload = curl_json(trace_command)
          assert any(trace.get("traceID") == trace_id for trace in trace_payload.get("data", [])), (
            "driven pre-reboot trace ID %s is absent" % trace_id
          )
          assert any(span.get("spanID") == response_span_id
            for trace in trace_payload.get("data", []) if trace.get("traceID") == trace_id
            for span in trace.get("spans", [])), "linked pre-reboot response span is absent"
          assert "panicked at" not in machine.succeed("journalctl -u jaunder.service --no-pager"), "server panic after reboot"
          ''}
        ''}
      '';
    };
  # The Rust coverage producer and its consumer are verdicts; the source probe
  # is preparation for `coverage-check probe-source` only.
  coverageChecks = rec {
    coverage = nonSubstitutable (craneLib.mkCargoDerivation (
      hostArgs
      # Source-based coverage uses LLVM's embedded coverage map
      # (-Cinstrument-coverage), not DWARF, so dropping debuginfo
      # shrinks the instrumented test binaries dramatically with no
      # loss of line coverage. Without this the instrumented link
      # exhausts the build filesystem and rust-lld dies with SIGBUS
      # writing its mmap'd output on the CI runner. The same settings
      # keep cargoArtifactsTest's dependency fingerprints fresh.
      // leanDevAndTestProfile
      // {
        src = coverageSrc;
        cargoArtifacts = cargoArtifactsTest;
        pname = "jaunder-coverage";
        # Stage the real CSR bundle + public assets so `server`'s
        # `build.rs` embeds a POPULATED `site::Site` under instrumentation
        # (#237). Without this the coverage sandbox has no bundle, and the
        # `serve_site` handler's asset-serving branch could only be
        # `cov:ignore`d; with it, the handler is exercised end-to-end by
        # its integration tests and genuinely measured. Same env the
        # release `jaunderBin` uses; `build.rs` copies from these paths.
        JAUNDER_CSR_BUNDLE_DIR = "${csrWasmBundle}";
        JAUNDER_PUBLIC_DIR = "${../public}";
        nativeBuildInputs = hostArgs.nativeBuildInputs ++ [
          coverageSandboxBin
          cargo-crap
          pkgs.cargo-llvm-cov
          pkgs.cargo-nextest
          pkgs.exiftool
          # Performance fixtures need Git provenance and jq.
          pkgs.git
          pkgs.jq
          pkgs.bash
          pkgs.coreutils
          # The sandbox admission regression evaluates an isolated local flake.
          pkgs.nix
          # The producer runs under pg-run so the whole test suite has a
          # throwaway PostgreSQL and storage/src/postgres/* gets
          # instrumented coverage. pg-run carries its own PostgreSQL.
          pgRun
        ];
        buildPhaseCargoCommand = ''
          export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.openssl pkgs.dav1d ]}:''${LD_LIBRARY_PATH:-}"
          mkdir -p emit-out
          # The producer emits checked stage evidence; the Nix gate and host coverage-check
          # consume its status and reports as separate authoritative boundaries.
          # A PostgreSQL start failure fails this build before the producer runs.
          pg-run coverage-sandbox emit --out emit-out
        '';
        installPhaseCommand = ''
          mkdir -p $out
          # Preserve controlled-red producer status and diagnostics even when report
          # stages did not run. Reports are copied only when their producer stages
          # produced them; their host consumer rejects missing or empty evidence.
          if test -e emit-out/status.json; then
            cp emit-out/status.json $out/status.json
          fi
          if test -d emit-out/diagnostics; then
            cp -r emit-out/diagnostics $out/diagnostics
          fi
          # emit-out/coverage-report.lcov is intentionally NOT copied: it is an
          # intermediate consumed only by `cargo crap`, not a gate output the host reads.
          if test -e emit-out/coverage-report.txt; then
            cp emit-out/coverage-report.txt $out/coverage-report.txt
          fi
          if test -e emit-out/crap-report.json; then
            cp emit-out/crap-report.json $out/crap-report.json
          fi
        '';
      }
    ));
    # Belt-and-suspenders: this sandbox consumer validates completed producer
    # evidence through the shared Rust contract, while host coverage-check consumes its
    # reports separately. Its `jaunder-coverage-gate` name stays broad-filtered.
    coverage-gate = nonSubstitutable (pkgs.runCommand "jaunder-coverage-gate" { nativeBuildInputs = [ coverageSandboxBin ]; } ''
      coverage-sandbox validate-status --status ${coverage}/status.json
      touch $out
    '');
    # Probe-only identity: its sole varying input is the filtered coverage
    # source. Keep this separate from coverage.drvPath, which also includes the
    # coverage producer's tooling and runtime inputs.
    coverage-source-probe = pkgs.runCommand "jaunder-coverage-source-probe" { src = coverageSrc; } ''
      touch $out
    '';
  };
  clippySourceFilter =
    path: type:
    # The generic Cargo-manifest fallback must not admit excluded patch metadata.
    if pkgs.lib.hasSuffix "/${sqlxSqlitePatchRoot}" path || pkgs.lib.hasInfix "/${sqlxSqlitePatchRoot}/" path then
      type == "directory" || sqlxSqlitePatchSource path
    else
    sqlxSqlitePatchSource path
    || type == "directory"
    || (
      !(pkgs.lib.hasSuffix ".md" path)
      && (
        pkgs.lib.hasSuffix ".css" path
        || pkgs.lib.hasSuffix "/nix/otel-processors.yaml" path
        || pkgs.lib.hasSuffix "/testdata/theme-repository/minimal/preview.png" path
        || builtins.any (suffix: pkgs.lib.hasSuffix suffix path) [
          "/Cargo.toml"
          "/Cargo.lock"
          "/rust-toolchain.toml"
          "/deny.toml"
          "/clippy.toml"
          "/.rustfmt.toml"
          "/.prettierrc.json"
          "/.prettierignore"
          "/sgconfig.yml"
        ]
        || builtins.any (directory: pkgs.lib.hasInfix "/${directory}/" path) (workspaceMembers ++ [
          ".cargo"
          "ast-grep"
          "public"
          "tools"
          "end2end"
          "elisp"
        ])
      )
    );
  clippySource = pkgs.lib.cleanSourceWith {
    src = craneLib.path ../.;
    filter =
      assert clippySourceFilter "${toString ../.}/Cargo.toml" "regular";
      assert clippySourceFilter "${toString ../.}/tools/Cargo.lock" "regular";
      assert clippySourceFilter "${toString ../.}/server/build.rs" "regular";
      assert clippySourceFilter "${toString ../.}/ux-sandbox/Cargo.toml" "regular";
      assert clippySourceFilter "${toString ../.}/ux-sandbox/src/main.rs" "regular";
      assert clippySourceFilter "${toString ../.}/csr/index.html" "regular";
      assert clippySourceFilter "${toString ../.}/testdata/theme-repository/minimal/preview.png" "regular";
      assert !(clippySourceFilter "${toString ../.}/README.md" "regular");
      assert !(clippySourceFilter "${toString ../.}/docs/ARCHITECTURE.md" "regular");
      assert builtins.all (relative: clippySourceFilter (cargoSourcePath relative) "directory") [
        "vendor" "${sqlxSqlitePatchRoot}" "${sqlxSqlitePatchRoot}/src" "${sqlxSqlitePatchRoot}/src/connection"
      ];
      assert builtins.all (relative: clippySourceFilter (cargoSourcePath relative) "regular") [
        "${sqlxSqlitePatchRoot}/Cargo.toml" "${sqlxSqlitePatchRoot}/src/lib.rs"
        "${sqlxSqlitePatchRoot}/src/connection/describe.rs"
        "${sqlxSqlitePatchRoot}/LICENSE-MIT" "${sqlxSqlitePatchRoot}/LICENSE-APACHE"
        "vendor/LICENSE-MIT" "vendor/LICENSE-APACHE"
      ];
      assert builtins.all (name: !(clippySourceFilter (cargoSourcePath "${sqlxSqlitePatchRoot}/${name}") "regular")) [
        "Cargo.lock" "Cargo.toml.orig" ".cargo-ok" ".cargo_vcs_info.json" "excluded.rs" "excluded.css"
      ];
      clippySourceFilter;
  };
  # Each leaf inherits a dependency build that runs the same `dev static` over
  # crane's dummy source, so Rust-only edits re-lint just the workspace crates.
  # `dev` arrives as its own filtered build, so tools/dev/ edits rebuild both.
  mkClippyLeaf =
    name:
    let
      args = hostArgs // leanDevAndTestProfile // {
        pname = "jaunder-${name}";
        src = clippySource;
        # Crane's dummy source keeps only the root lock; tools-clippy needs its own.
        extraDummyScript = hostArgs.extraDummyScript + ''
          cp ${../tools/Cargo.lock} "$out/tools/Cargo.lock"
        '';
        nativeBuildInputs = [ devBin ] ++ hostArgs.nativeBuildInputs;
        LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.openssl pkgs.dav1d ];
        JAUNDER_PRODUCT_CARGO_HOME = "${appOfflineCargoHome}";
        JAUNDER_TOOLS_CARGO_HOME = "${toolsOfflineCargoHome}";
        # Nested tools Cargo would otherwise use tools/target, which crane never archives.
        CARGO_TARGET_DIR = "target";
        doCheck = false;
        buildPhaseCargoCommand = "dev static ${name} --sandbox";
      };
    in
    craneLib.mkCargoDerivation (args // {
      cargoArtifacts = craneLib.buildDepsOnly args;
      doInstallCargoArtifacts = false;
      installPhaseCommand = "touch $out";
    });
in
{

  internals = {
    inherit mkE2eCheck mkPerformanceProducer selectPerformanceProducers mkUpgradeCheck;
  };
  packages = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
    {
# The Playwright package beneath each NixOS test result: test machinery, not
# test evidence. The upgrade check reads an earlier revision's copy.
e2e-support = e2ePackage;
# The e2e aggregate: a symlinkJoin of every browser/backend `e2e-*`
# check, exposed as `checks.e2e`; `dev` uses the individual lane producers.
# Adding a new browser/backend combo automatically joins it here. Its
# `jaunder-e2e*` name keeps it out of the cachix push, so building it
# always realizes the underlying VM checks rather than substituting a
# cached aggregate.
e2e-checks = nonSubstitutable (pkgs.symlinkJoin {
  name = "jaunder-e2e-checks";
  paths = builtins.attrValues (
    pkgs.lib.filterAttrs (name: _: pkgs.lib.hasPrefix "e2e-" name) self.checks.${system}
  );
});
wasm-coverage-chromium = mkWasmCoverageProducer { browser = "chromium"; };
wasm-coverage-firefox = mkWasmCoverageProducer { browser = "firefox"; };
wasm-coverage-chromium-export-failure = mkWasmCoverageProducer {
  browser = "chromium";
  failure = "export";
};
wasm-coverage-firefox-mapping-failure = mkWasmCoverageProducer {
  browser = "firefox";
  failure = "mapping";
};
wasm-coverage-chromium-early-playwright-failure = mkWasmCoverageProducer {
  browser = "chromium";
  failure = "early";
};
}
// pkgs.lib.optionalAttrs (measurementCacheBuster != "") {
wasm-coverage-measure-chromium-baseline = mkWasmCoverageMeasurementProducer {
  browser = "chromium";
  mode = "baseline";
  cacheBuster = measurementCacheBuster;
};
wasm-coverage-measure-chromium-instrumented = mkWasmCoverageMeasurementProducer {
  browser = "chromium";
  mode = "instrumented";
  cacheBuster = measurementCacheBuster;
};
wasm-coverage-measure-firefox-baseline = mkWasmCoverageMeasurementProducer {
  browser = "firefox";
  mode = "baseline";
  cacheBuster = measurementCacheBuster;
};
wasm-coverage-measure-firefox-instrumented = mkWasmCoverageMeasurementProducer {
  browser = "firefox";
  mode = "instrumented";
  cacheBuster = measurementCacheBuster;
};
    }
    // e2eWorkers2ControlPackages
    // e2eWorkers4ControlPackages
    // e2eSingleWorkerPackages
  );

  checks = pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux (
e2eGateChecks
// coverageChecks
// {
  wasm-tests = assert sourceMembershipAssertions; craneLib.cargoTest (
    commonArgs
    // {
      src = wasmTestSrc;
    }
    // {
      cargoArtifacts = craneLib.buildDepsOnly (
        commonArgs
        // leanTestProfile
        // {
          src = wasmTestSrc;
        }
        // {
          CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
          cargoExtraArgs = "-p client";
          doCheck = false;
        }
      );
      pname = "jaunder-wasm-tests";
      CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
      # wasm-bindgen-test diagnostics do not depend on native DWARF.
      CARGO_PROFILE_TEST_DEBUG = "0";
      cargoTestExtraArgs = "-p client";
      nativeBuildInputs = commonArgs.nativeBuildInputs ++ [ wasm-bindgen-cli ];
      CHROMEDRIVER = "${pkgs.chromedriver}/bin/chromedriver";
      CHROMEDRIVER_ARGS = "--verbose";
      WASM_BINDGEN_TEST_WEBDRIVER_JSON = "${wasmTestWebdriverConfig}";
      preCheck = ''
        export XDG_CONFIG_HOME="$TMPDIR/chromium-config"
        mkdir -p "$XDG_CONFIG_HOME"
      '';
    }
  );

  # Optional browser/backend join; `dev` preserves individual producer verdicts.
  # `e2e-checks` aggregates every browser/backend `checks.e2e-*` combo
  # (now 4); they are independent derivations realized in parallel up
  # to the host `max-jobs` (CI's install-nix-action sets `max-jobs =
  # auto`; a plain dev box defaults to 1 and runs them serially). The
  # aggregate's name stays under `jaunder-e2e*`, so the cachix
  # pushFilter still excludes it — the VM runs are never substituted
  # from a cached aggregate.
  e2e = self.packages.${system}.e2e-checks;

  jaunder-stack-module = jaunderStackModuleCheck;
  jaunder-caddy-log-ingest = pkgs.testers.nixosTest {
    name = "jaunder-caddy-log-ingest";
    globalTimeout = 600;
    nodes.machine = { lib, pkgs, ... }: {
      imports = [ self.nixosModules.jaunder-stack ];
      virtualisation.memorySize = 2048;
      boot.loader.grub.devices = [ "nodev" ];
      environment.systemPackages = [ pkgs.curl pkgs.jq ];
      services.jaunder.instances."jaunder.stack.test".name = "jaunder";
      services.jaunder.stack = {
        instances."jaunder.stack.test".enable = true;
        observability = {
          hostName = "observe.stack.test";
          basicAuth = {
            username = "operator";
            passwordHash = "$2a$14$3XbcVHEiOPQs7JeFsE4L6.viyrrG.5pCGkdC5yzH5WK4pGCIm4u4S";
          };
        };
      };
      services.caddy.virtualHosts."jaunder.stack.test".extraConfig = lib.mkAfter ''
        tls internal
        header Set-Cookie "issue2294-set-cookie-secret"
      '';
      services.caddy.virtualHosts."observe.stack.test".extraConfig = lib.mkAfter ''
        tls internal
        header Set-Cookie "issue2294-set-cookie-secret"
      '';
      system.stateVersion = "26.05";
    };
    testScript = ''
      import calendar
      import json

      machine.start()
      for unit in ["caddy", "victorialogs", "opentelemetry-collector", "jaunder"]:
        machine.wait_for_unit(unit, timeout=90)
      machine.wait_for_open_port(443)
      machine.wait_for_open_port(9428)

      log_dir = "/var/log/caddy"
      app_file = "access-jaunder.stack.test.log"
      obs_file = "access-observe.stack.test.log"
      secrets = [
        "issue2294-cookie-secret", "issue2294-auth-secret",
        "issue2294-proxy-auth-secret", "issue2294-set-cookie-secret",
      ]

      def request_app(marker, fail=True):
        machine.succeed(
          "curl -ksS" + ("f" if fail else "") + " --resolve jaunder.stack.test:443:127.0.0.1 "
          + "https://jaunder.stack.test/?proof=" + marker
          + " -H 'Cookie: issue2294-cookie-secret'"
          + " -H 'Authorization: issue2294-auth-secret'"
          + " -H 'Proxy-Authorization: issue2294-proxy-auth-secret' > /dev/null"
        )

      def request_observability(marker):
        machine.succeed(
          "curl -ksSf --resolve observe.stack.test:443:127.0.0.1 "
          + "-u operator:stack-password https://observe.stack.test/metrics/?proof=" + marker
          + " -H 'Cookie: issue2294-cookie-secret'"
          + " -H 'Proxy-Authorization: issue2294-proxy-auth-secret' > /dev/null"
        )

      caddy_query = "curl -fsSG --data-urlencode 'query=service.name:caddy' http://127.0.0.1:9428/logs/select/logsql/query"

      def stored(marker):
        output = machine.succeed(caddy_query)
        records = [json.loads(line) for line in output.splitlines() if line]
        return [record for record in records if marker in record.get("request.uri", "")]

      def wait_stored(marker):
        machine.wait_until_succeeds(caddy_query + " | grep -F " + marker, timeout=120)

      def file_record(name, marker):
        lines = machine.succeed("cat " + log_dir + "/" + name).splitlines()
        matching = [json.loads(line) for line in lines if marker in line]
        assert len(matching) == 1, (name, marker, matching)
        return matching[0]

      def time_ns(value):
        # VictoriaLogs returns RFC 3339 UTC with up to nine fractional digits.
        whole, _, rest = value.rstrip("Z").partition(".")
        seconds = calendar.timegm(tuple(int(part) for part in whole.replace("T", "-").replace(":", "-").split("-")))
        return seconds * 1_000_000_000 + int(rest.ljust(9, "0"))

      # Shipping does not need the host journal; the files are group-readable.
      assert machine.succeed("systemctl show -p SupplementaryGroups --value opentelemetry-collector").split() == ["caddy"]
      machine.fail("systemctl cat systemd-journal-upload.service")
      assert machine.succeed("systemctl show -p LogNamespace --value caddy").strip() == ""

      # Access records from both managed hosts arrive once, as separate fields.
      app_marker = "issue2294-app-record"
      obs_marker = "issue2294-observability-record"
      request_app(app_marker)
      request_observability(obs_marker)
      for name, marker in [(app_file, app_marker), (obs_file, obs_marker)]:
        wait_stored(marker)
        records = stored(marker)
        assert len(records) == 1, (marker, records)
        record = records[0]
        source = file_record(name, marker)
        assert record["_msg"] == "handled request", record
        assert record["log.file.name"] == name, record
        assert record["status"] == "200", record
        assert record["request.host"] == source["request"]["host"], record
        assert abs(time_ns(record["_time"]) - source["ts"] * 1e9) <= 1_000, (record["_time"], source["ts"])
        for header in ["Cookie", "Authorization", "Proxy-Authorization"]:
          assert json.loads(record["request.headers." + header]) == ["REDACTED"], (header, record)
        assert json.loads(record["resp_headers.Set-Cookie"]) == ["REDACTED"], record
        for secret in secrets:
          assert secret not in json.dumps(record), (secret, record)
        print("issue2294-stored-record=" + json.dumps(record, sort_keys=True))

      for name in ["caddy.log", app_file, obs_file]:
        assert machine.succeed("stat -c '%a %U %G' " + log_dir + "/" + name).strip() == "640 caddy caddy", name

      # A Caddy service error reaches the store from the global logger's file.
      error_marker = "issue2294-upstream-error"
      machine.succeed("systemctl stop jaunder")
      request_app(error_marker, fail=False)
      machine.wait_until_succeeds(
        caddy_query + " | grep -F " + error_marker + " | grep -F '\"log.file.name\":\"caddy.log\"'",
        timeout=120,
      )
      errors = [record for record in stored(error_marker) if record["log.file.name"] == "caddy.log"]
      assert len(errors) == 1 and errors[0]["severity_text"] == "error", errors
      assert errors[0]["status"] == "502", errors
      machine.succeed("systemctl start jaunder")
      machine.wait_for_unit("jaunder", timeout=90)
      machine.wait_until_succeeds("test -S /run/jaunder/jaunder/jaunder.sock", timeout=60)

      # Records written while the Collector is stopped arrive after it starts,
      # and its persisted offsets do not resend earlier records.
      earlier = [app_marker, obs_marker]
      restart_marker = "issue2294-collector-restart"
      machine.succeed("systemctl stop opentelemetry-collector")
      request_app(restart_marker)
      machine.succeed("systemctl start opentelemetry-collector")
      wait_stored(restart_marker)
      assert len(stored(restart_marker)) == 1, stored(restart_marker)
      counts = {marker: len(stored(marker)) for marker in earlier}
      assert counts == {marker: 1 for marker in earlier}, counts

      # The export queue is persisted: a record already read and queued during a
      # store outage survives a Collector restart within that outage.
      outage_marker = "issue2294-store-outage"
      # Only a retry for this outage shows the record has left the file.
      outage_start = machine.succeed("date +@%s").strip()
      machine.succeed("systemctl stop victorialogs")
      request_app(outage_marker)
      machine.wait_until_succeeds(
        "journalctl -u opentelemetry-collector --since " + outage_start
        + " --no-pager -o cat | grep -F otlphttp/caddy | grep -Ei 'retry|failed'",
        timeout=60,
      )
      machine.succeed("systemctl restart opentelemetry-collector")
      machine.wait_for_unit("opentelemetry-collector", timeout=60)
      machine.succeed("systemctl start victorialogs")
      machine.wait_for_open_port(9428)
      wait_stored(outage_marker)
      assert len(stored(outage_marker)) >= 1, stored(outage_marker)
    '';
  };
  # Two isolated instances behind one stack (#2324): each host serves its own
  # data, nothing of one instance is reachable by the other's user, a restart
  # leaves the other running, and the shared stores tell their signals apart.
  jaunder-stack-multi-instance = pkgs.testers.nixosTest {
    name = "jaunder-stack-multi-instance";
    globalTimeout = 600;
    nodes.machine = { lib, pkgs, ... }: {
      imports = [ self.nixosModules.jaunder-stack ];
      virtualisation.memorySize = 2048;
      boot.loader.grub.devices = [ "nodev" ];
      environment.systemPackages = [ pkgs.curl pkgs.jq ];
      services.jaunder.stack.instances = {
        "alpha.stack.test".enable = true;
        "beta.stack.test" = {
          enable = true;
          database = "postgresql";
        };
      };
      services.caddy.virtualHosts."alpha.stack.test".extraConfig = lib.mkAfter "tls internal";
      services.caddy.virtualHosts."beta.stack.test".extraConfig = lib.mkAfter "tls internal";
      system.stateVersion = "26.05";
    };
    testScript = ''
      import json
      import shlex

      instances = {
        "alpha": {
          "host": "alpha.stack.test",
          "name": "jaunder-alpha-stack-test",
          "db": "sqlite:/var/lib/jaunder-alpha-stack-test/data/jaunder.db",
          "title": "Alpha Instance 2324",
          "trace_id": "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1",
        },
        "beta": {
          "host": "beta.stack.test",
          "name": "jaunder-beta-stack-test",
          "db": "postgresql://jaunder-beta-stack-test@localhost/jaunder-beta-stack-test?host=/run/postgresql",
          "title": "Beta Instance 2324",
          "trace_id": "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2",
        },
      }

      def socket(instance):
        return "/run/jaunder/" + instance["name"] + "/jaunder.sock"

      def https(instance, path):
        return machine.succeed(
          "curl --connect-timeout 5 --max-time 20 -ksSf"
          + " --resolve " + instance["host"] + ":443:127.0.0.1"
          + " https://" + instance["host"] + path
        )

      def wait_served(instance):
        machine.wait_for_unit(instance["name"] + ".service", timeout=90)
        machine.wait_until_succeeds("test -S " + socket(instance), timeout=60)

      def main_pid(instance):
        return machine.succeed("systemctl show --property MainPID --value " + instance["name"] + ".service").strip()

      def query_json(command):
        return [json.loads(line) for line in machine.succeed(command).splitlines() if line.strip()]

      machine.start()
      for unit in ["caddy", "postgresql", "opentelemetry-collector", "victorialogs", "victoriatraces"]:
        machine.wait_for_unit(unit, timeout=90)
      for instance in instances.values():
        wait_served(instance)
      machine.wait_for_open_port(443)

      # Separate users, state directories and units.
      for instance in instances.values():
        name = instance["name"]
        assert machine.succeed("stat -c %U:%G:%a /var/lib/" + name).strip() == name + ":" + name + ":700"
        assert machine.succeed("systemctl show --property User --value " + name + ".service").strip() == name
        assert machine.succeed("stat -c %U:%G:%a " + socket(instance)).strip() == name + ":caddy:770"
        machine.succeed("runuser -u caddy -- curl -sSf -o /dev/null --unix-socket " + socket(instance) + " http://" + instance["host"] + "/")
      assert not [row for row in machine.succeed("ss -ltnpH").splitlines() if "jaunder" in row], "an instance has a TCP listener"
      alpha, beta = instances["alpha"], instances["beta"]
      machine.succeed("runuser -u " + alpha["name"] + " -- test -e /var/lib/" + alpha["name"] + "/data/jaunder.db")
      # Neither the other instance's user nor any non-proxy user reaches its data or socket.
      for intruder, target in [(beta, alpha), (alpha, beta)]:
        machine.fail("runuser -u " + intruder["name"] + " -- ls /var/lib/" + target["name"])
        machine.fail("runuser -u " + intruder["name"] + " -- curl -sS -o /dev/null --unix-socket " + socket(target) + " http://localhost/")
      machine.fail("runuser -u " + beta["name"] + " -- test -r /var/lib/" + alpha["name"] + "/data/jaunder.db")

      # Each host serves its own instance's data. Configuring a site (feeds
      # need its base URL) restarts only that instance; the other's process
      # is untouched and keeps serving.
      for instance, other in [(alpha, beta), (beta, alpha)]:
        other_pid = main_pid(other)
        machine.succeed("systemctl stop " + instance["name"] + ".service")
        for key, value in [("site.base_url", "https://" + instance["host"] + "/"), ("site.title", instance["title"])]:
          machine.succeed(
            "runuser -l " + instance["name"] + " -c "
            + shlex.quote("jaunder site-config set --db " + shlex.quote(instance["db"]) + " " + key + " " + shlex.quote(value))
          )
        machine.succeed("systemctl start " + instance["name"] + ".service")
        wait_served(instance)
        assert main_pid(other) == other_pid, "restarting " + instance["name"] + " restarted " + other["name"]
        https(other, "/")
      for instance, other in [(alpha, beta), (beta, alpha)]:
        feed = https(instance, "/feed.atom")
        assert instance["title"] in feed, feed
        assert other["title"] not in feed, feed

      # The shared stores tell the instances' signals apart.
      for instance in instances.values():
        status = machine.succeed(
          "curl --connect-timeout 5 --max-time 20 -ksS -o /dev/null -w '%{http_code}'"
          + " --resolve " + instance["host"] + ":443:127.0.0.1"
          + " -H " + shlex.quote("traceparent: 00-" + instance["trace_id"] + "-0123456789abcdef-01")
          + " https://" + instance["host"] + "/atompub/nonexistent/posts"
        )
        assert status == "401", status
      for instance in instances.values():
        log_query = (
          "curl -fsSG --data-urlencode " + shlex.quote("query=trace_id:" + instance["trace_id"])
          + " http://127.0.0.1:9428/logs/select/logsql/query"
        )
        machine.wait_until_succeeds(log_query + " | grep -q .", timeout=120)
        records = query_json(log_query)
        assert records and all(record.get("service.instance.id") == instance["name"] for record in records), records
        trace_query = "curl -fsS http://127.0.0.1:10428/traces/select/jaeger/api/traces/" + instance["trace_id"]
        machine.wait_until_succeeds(trace_query + " | jq -e '.data | length > 0'", timeout=120)
        trace = json.loads(machine.succeed(trace_query))
        identities = {
          tag["value"]
          for found in trace["data"]
          for process in found["processes"].values()
          for tag in process.get("tags", [])
          if tag["key"] == "service.instance.id"
        }
        assert identities == {instance["name"]}, trace
    '';
  };
  jaunder-stack-sqlite-bcrypt = mkJaunderStackVmCheck {
    checkName = "jaunder-stack-sqlite-bcrypt";
    runtimeCredentials = true;
    passwordHash = "$2a$14$3XbcVHEiOPQs7JeFsE4L6.viyrrG.5pCGkdC5yzH5WK4pGCIm4u4S";
    captureSignals = true;
    persistSignals = true;
  };
  jaunder-stack-sqlite-argon2id = mkJaunderStackVmCheck {
    checkName = "jaunder-stack-sqlite-argon2id";
    runtimeCredentials = true;
    runtimeAlgorithm = "argon2id";
    passwordHash = "$argon2id$v=19$m=47104,t=1,p=1$lF4nDRbJX4Fmyz51MRZ4+Q$YArAYMGOutNEtB7Pv8Fa9CNZ75tfV+5W3kUvP8m+7gQ";
  };
  jaunder-stack-postgresql = mkJaunderStackVmCheck {
    checkName = "jaunder-stack-postgresql";
    passwordHash = "$2a$14$3XbcVHEiOPQs7JeFsE4L6.viyrrG.5pCGkdC5yzH5WK4pGCIm4u4S";
    database = "postgresql";
    captureSignals = true;
  };

  # The producer combines pure and server-backed ERT observations in
  # one VM, returning controlled outcomes as fixed artifacts for the
  # host-side authoritative consumer.
  elisp-coverage-producer = pkgs.testers.nixosTest {
    name = "jaunder-elisp-coverage-producer";
    nodes.machine = _: {
      virtualisation.memorySize = 4096;
      virtualisation.cores = 2;
      environment.systemPackages = [
        emacsForCi
        jaunderBin
        pkgs.curl
        pkgs.exiftool
      ];
    };
    testScript = ''
      machine.start()
      machine.wait_for_unit("multi-user.target")
      machine.succeed("mkdir -p /tmp/elisp-coverage")
      machine.succeed(
          "JAUNDER_TEST_BINARY=${jaunderBin}/bin/jaunder "
          + "JAUNDER_TEST_IMAGE_DIR=${../image-strip/tests/fixtures} "
          + "JAUNDER_ELISP_COVERAGE_DIR=/tmp/elisp-coverage "
          + "emacs --batch -Q -l ${emacsSrc}/scripts/run-coverage.el"
      )
      machine.succeed(
          "test -s /tmp/elisp-coverage/lcov.info"
          + " && test -s /tmp/elisp-coverage/summary.txt"
          + " && test -s /tmp/elisp-coverage/status.json"
      )
      machine.copy_from_machine("/tmp/elisp-coverage/lcov.info", "elisp-coverage")
      machine.copy_from_machine("/tmp/elisp-coverage/summary.txt", "elisp-coverage")
      machine.copy_from_machine("/tmp/elisp-coverage/status.json", "elisp-coverage")
    '';
  };

# Discrete terminal Clippy verdicts. Each runs one catalogued Cargo command;
# the aggregate only depends on their outputs and never repeats linting.
product-core-clippy = mkClippyLeaf "product-core-clippy";
web-server-clippy = mkClippyLeaf "web-server-clippy";
web-no-server-clippy = mkClippyLeaf "web-no-server-clippy";
client-host-clippy = mkClippyLeaf "client-host-clippy";
wasm-clippy = mkClippyLeaf "wasm-clippy";
tools-clippy = mkClippyLeaf "tools-clippy";
clippy-aggregate = pkgs.runCommand "clippy-aggregate" { } ''
  test -e ${self.checks.${system}.product-core-clippy}
  test -e ${self.checks.${system}.web-server-clippy}
  test -e ${self.checks.${system}.web-no-server-clippy}
  test -e ${self.checks.${system}.client-host-clippy}
  test -e ${self.checks.${system}.wasm-clippy}
  test -e ${self.checks.${system}.tools-clippy}
  touch $out
'';
# Documentation formatting needs only the shared `dev` check and pinned tools.
static-docs =
  let
    staticDocsSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        path: type:
        let
          relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
          ignored =
            relative == ".claude"
            || pkgs.lib.hasPrefix ".claude/" relative;
        in
        !ignored
        && (
          type == "directory"
          || pkgs.lib.hasSuffix ".md" path
          || pkgs.lib.hasSuffix "/.prettierrc.json" path
          || pkgs.lib.hasSuffix "/.prettierignore" path
        );
    };
  in
  pkgs.runCommand "static-docs"
    {
      nativeBuildInputs = [ devBin pkgs.prettier ];
    }
    ''
      cp --no-preserve=mode -r ${staticDocsSrc} src
      cd src
      dev static prettier-markdown --sandbox
      touch $out
    '';
# Exercise link safety with fixtures and both real dependency pins.
node-modules-setup = pkgs.runCommand "node-modules-setup-test"
  { nativeBuildInputs = [ pkgs.bash pkgs.coreutils pkgs.diffutils ]; }
  ''
    bash ${./tests/node-modules-setup.sh} ${nodeModulesSetup}/bin/setup-e2e-node-modules \
      ${e2ePackage}/node_modules \
      ${pkgs.playwright-test}/lib/node_modules/@playwright/test
    touch $out
  '';
# Keep the compiler project explicit; dependencies still come from the existing
# whole-end2end e2ePackage, whose broader invalidation coupling is intentional.
static-typescript =
  let
    staticTypeScriptSourceFilter =
      path: type:
      let
        relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
      in
      type == "directory"
      || (
        pkgs.lib.hasPrefix "end2end/" relative
        && (
          pkgs.lib.hasSuffix ".ts" path
          || pkgs.lib.hasSuffix ".tsx" path
          || builtins.elem relative [
            "end2end/tsconfig.json"
            "end2end/package.json"
            "end2end/package-lock.json"
          ]
        )
      );
    staticTypeScriptSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        assert staticTypeScriptSourceFilter "${toString ../.}/end2end/tests/example.ts" "regular";
        assert staticTypeScriptSourceFilter "${toString ../.}/end2end/tests/example.tsx" "regular";
        assert staticTypeScriptSourceFilter "${toString ../.}/end2end/types/example.d.ts" "regular";
        assert staticTypeScriptSourceFilter "${toString ../.}/end2end/tsconfig.json" "regular";
        assert staticTypeScriptSourceFilter "${toString ../.}/end2end/package.json" "regular";
        assert staticTypeScriptSourceFilter "${toString ../.}/end2end/package-lock.json" "regular";
        assert !(staticTypeScriptSourceFilter "${toString ../.}/server/src/lib.rs" "regular");
        assert !(staticTypeScriptSourceFilter "${toString ../.}/end2end/README.md" "regular");
        staticTypeScriptSourceFilter;
    };
  in
  pkgs.runCommand "static-typescript"
    {
      # `dev` arrives as its own filtered build, so tools/dev/ edits rebuild this.
      nativeBuildInputs = [
        devBin
        pkgs.nodejs
        pkgs.typescript
      ];
      E2E_TYPES_NODE_MODULES = "${e2ePackage}/node_modules";
      E2E_PLAYWRIGHT_TEST = "${pkgs.playwright-test}/lib/node_modules/@playwright/test";
    }
    ''
      # Provisioning owns ignored node_modules, not the checkout source filter.
      cp --no-preserve=mode -r ${staticTypeScriptSrc} src
      cd src
      ${nodeModulesSetup}/bin/setup-e2e-node-modules "$E2E_TYPES_NODE_MODULES" "$E2E_PLAYWRIGHT_TEST"
      dev static tsc --sandbox
      touch $out
    '';
# `dev`'s own quality gate: formatting, lint, strict types, and its tests at
# 100% statement and branch coverage, subprocesses included.
dev-python = pkgs.runCommand "dev-python"
  {
    nativeBuildInputs = [
      devPythonCheck
      pkgs.ruff
      # The CLI tests run `dev` inside throwaway Git checkouts.
      pkgs.git
      # `dev wasm-audit`'s crate rollup is tested against real twiggy output.
      pkgs.twiggy
    ];
  }
  ''
    cp --no-preserve=mode -r ${devCheckSrc} src
    cd src
    ruff format --check .
    ruff check .
    mypy --strict .
    # `repository` tests need the repository, jq or Nix, which this filtered
    # source and sandbox lack; CI's host lane runs exactly those.
    coverage run -m pytest -q -m "not repository"
    coverage combine
    coverage report
    touch $out
  '';
# The tools workspace's doctests, a plain `cargo test --doc` over a source in
# which every tools member is real (`toolsDocTestSrc`), reusing the shared tools
# dependency build. `tools/` has no doctests and sits outside the ADR-0095 fence
# population, so nothing is reconciled here.
tools-doctests = toolsBuild.docTest {
  pname = "jaunder-tools-doctests";
  src = toolsDocTestSrc;
};
# Standalone pure ERT verdict. The combined pure/live coverage producer is separate.
static-ert =
  let
    staticErtSourceFilter = path: type:
      let
        relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
      in
      type == "directory"
      || (pkgs.lib.hasPrefix "elisp/" relative && !(pkgs.lib.hasSuffix ".md" path));
    staticErtSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        assert staticErtSourceFilter "${toString ../.}/elisp/test/new-test.el" "regular";
        assert staticErtSourceFilter "${toString ../.}/elisp/test/fixture.bin" "regular";
        assert !(staticErtSourceFilter "${toString ../.}/elisp/README.md" "regular");
        assert !(staticErtSourceFilter "${toString ../.}/server/src/lib.rs" "regular");
        staticErtSourceFilter;
    };
  in
  pkgs.runCommand "static-ert"
    {
      nativeBuildInputs = [ devBin emacsForCi pkgs.git ];
      TZDIR = "${pkgs.tzdata}/share/zoneinfo";
    }
    ''
      cp --no-preserve=mode -r ${staticErtSrc} src
      cd src
      dev static ert --sandbox
      touch $out
    '';
# Elisp formatter verification and warning-as-error byte-compilation share one
# narrow leaf; `dev` owns both command definitions on host and in Nix.
static-elisp =
  let
    staticElispSourceFilter =
      path: type:
      let
        relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
      in
      (type == "directory" && (toString path == toString ../. || relative == "elisp" || pkgs.lib.hasPrefix "elisp/" relative))
      || (pkgs.lib.hasPrefix "elisp/" relative && !(pkgs.lib.hasSuffix ".md" path));
    staticElispSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        assert staticElispSourceFilter (cargoSourcePath "elisp/scripts/format.el") "regular";
        assert staticElispSourceFilter (cargoSourcePath "elisp/scripts/byte-compile.el") "regular";
        assert staticElispSourceFilter (cargoSourcePath "elisp/test/jaunder-publish-test.el") "regular";
        assert staticElispSourceFilter (cargoSourcePath "elisp") "directory";
        assert !(staticElispSourceFilter (cargoSourcePath "elisp/README.md") "regular");
        assert !(staticElispSourceFilter (cargoSourcePath "server/src/lib.rs") "regular");
        assert !(staticElispSourceFilter (cargoSourcePath "server/src") "directory");
        assert !(staticElispSourceFilter (cargoSourcePath "server") "directory");
        staticElispSourceFilter;
    };
  in
  pkgs.runCommand "static-elisp"
    {
      nativeBuildInputs = [ devBin emacsForCi ];
      TZDIR = "${pkgs.tzdata}/share/zoneinfo";
    }
    ''
      cp --no-preserve=mode -r ${staticElispSrc} src
      cd src
      dev static elisp-fmt --sandbox
      dev static byte-compile --sandbox
      touch $out
    '';
# Cargo fmt's product/tools populations overlap. Keep their shared verdict and
# the scoped Leptos formatter together, without compiling the residual checks.
rust-format =
  let
    rustFormatSourceFilter = path: type:
      let
        relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
      in
      if relative == sqlxSqlitePatchRoot || pkgs.lib.hasPrefix "${sqlxSqlitePatchRoot}/" relative then
        type == "directory" || sqlxSqlitePatchSource path
      else
      sqlxSqlitePatchSource path
      || type == "directory"
      || pkgs.lib.hasSuffix ".rs" path
      || builtins.any (suffix: pkgs.lib.hasSuffix suffix path) [
        "/Cargo.toml"
        "/Cargo.lock"
        "/rust-toolchain.toml"
        "/.rustfmt.toml"
        "/rustfmt.toml"
        "/leptosfmt.toml"
      ]
      || pkgs.lib.hasPrefix ".cargo/" relative;
    rustFormatSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        assert rustFormatSourceFilter (cargoSourcePath "web/src/lib.rs") "regular";
        assert !(rustFormatSourceFilter (cargoSourcePath "docs/ARCHITECTURE.md") "regular");
        rustFormatSourceFilter;
    };
  in
  pkgs.runCommand "rust-format"
    {
      # These bring their real transitive source/vendor/build closures; the
      # direct source filter alone does not promise cache isolation.
      # scoped-leptosfmt runs the formatter through `dev` as well.
      nativeBuildInputs = [ devBin self.packages.${system}.repository-policy toolchain pkgs.leptosfmt ];
      JAUNDER_PRODUCT_CARGO_HOME = "${appOfflineCargoHome}";
      JAUNDER_TOOLS_CARGO_HOME = "${toolsOfflineCargoHome}";
    }
    ''
      cp --no-preserve=mode -r ${rustFormatSrc} src
      cd src
      dev static rust-format --sandbox
      touch $out
    '';
static-e2e-census =
  let
    censusSourceFilter = path: type:
      let relative = pkgs.lib.removePrefix "${toString ../.}/" (toString path);
      in type == "directory"
        || (pkgs.lib.hasPrefix "end2end/" relative && !(pkgs.lib.hasSuffix ".md" relative));
    censusSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        assert censusSourceFilter "${toString ../.}/end2end/e2eCensusContract.ts" "regular";
        assert censusSourceFilter "${toString ../.}/end2end/playwright.config.ts" "regular";
        assert censusSourceFilter "${toString ../.}/end2end/tests/theme-helpers.ts" "regular";
        assert censusSourceFilter "${toString ../.}/end2end/tests/fixtures/theme-package/roboto-regular.woff2" "regular";
        assert censusSourceFilter "${toString ../.}/end2end/package.json" "regular";
        assert censusSourceFilter "${toString ../.}/end2end/package-lock.json" "regular";
        assert !(censusSourceFilter "${toString ../.}/end2end/README.md" "regular");
        assert !(censusSourceFilter "${toString ../.}/server/src/lib.rs" "regular");
        censusSourceFilter;
    };
  in
  pkgs.runCommand "static-e2e-census"
    {
      nativeBuildInputs = [ pkgs.nodejs pkgs.playwright-test ];
      E2E_TYPES_NODE_MODULES = "${e2ePackage}/node_modules";
      E2E_PLAYWRIGHT_TEST = "${pkgs.playwright-test}/lib/node_modules/@playwright/test";
      JAUNDER_E2E_PLAYWRIGHT_CLI = "${pkgs.playwright-test}/lib/node_modules/@playwright/test/cli.js";
    }
    ''
      cp --no-preserve=mode -r ${censusSrc} src
      cd src
      ${nodeModulesSetup}/bin/setup-e2e-node-modules "$E2E_TYPES_NODE_MODULES" "$E2E_PLAYWRIGHT_TEST"
      node end2end/e2eCensusContract.ts
      touch $out
    '';
static-code =
  # Force the optional performance surface in the existing static gate so
  # shared VM-wrapper changes cannot silently leave measurement producers stale.
  assert import ./performance-contract.nix {
    inherit mkPerformanceProducer selectPerformanceProducers;
  };
  let
    staticCodeSourceFilter =
      path: type:
      if pkgs.lib.hasSuffix "/${sqlxSqlitePatchRoot}" path || pkgs.lib.hasInfix "/${sqlxSqlitePatchRoot}/" path then
        type == "directory" || sqlxSqlitePatchSource path
      else
      sqlxSqlitePatchSource path
      || (type == "directory"
        && !(pkgs.lib.hasSuffix "/elisp" path || pkgs.lib.hasInfix "/elisp/" path))
      || (
        !(pkgs.lib.hasSuffix ".md" path)
        && (
          pkgs.lib.hasSuffix ".css" path
          || pkgs.lib.hasSuffix "/nix/otel-processors.yaml" path
          || pkgs.lib.hasSuffix "/testdata/theme-repository/minimal/preview.png" path
          || builtins.any (suffix: pkgs.lib.hasSuffix suffix path) [
            "/Cargo.toml"
            "/Cargo.lock"
            "/rust-toolchain.toml"
            "/deny.toml"
            "/clippy.toml"
            "/.rustfmt.toml"
            "/.prettierrc.json"
            "/.prettierignore"
            "/sgconfig.yml"
          ]
          || builtins.any (directory: pkgs.lib.hasInfix "/${directory}/" path) (workspaceMembers ++ [
            ".cargo"
            "ast-grep"
            "public"
            "tools"
            "end2end"
          ])
        )
      );
    staticCodeSrc = pkgs.lib.cleanSourceWith {
      src = craneLib.path ../.;
      filter =
        # Every root workspace member must retain real Cargo targets for metadata.
        assert builtins.all (member:
          staticCodeSourceFilter (cargoSourcePath "${member}/Cargo.toml") "regular"
          && staticCodeSourceFilter (cargoSourcePath "${member}/src/main.rs") "regular"
        ) workspaceMembers;
        assert staticCodeSourceFilter (cargoSourcePath "ux-sandbox/tests/lifecycle.rs") "regular";
        assert staticCodeSourceFilter "/source/unlisted/theme.css" "regular";
        assert staticCodeSourceFilter "/source/nix/otel-processors.yaml" "regular";
        assert !(staticCodeSourceFilter "/source/unlisted/src/lib.rs" "regular");
        assert !(staticCodeSourceFilter "/source/elisp" "directory");
        assert !(staticCodeSourceFilter "/source/elisp/scripts" "directory");
        assert !(staticCodeSourceFilter "/source/elisp/scripts/format.el" "regular");
        assert (staticCodeSourceFilter "/source/testdata/theme-repository/minimal/preview.png" "regular");
        assert !(staticCodeSourceFilter "/source/testdata/unrelated.png" "regular");
        staticCodeSourceFilter;
    };
  in
  pkgs.runCommand "static-code"
    {
      nativeBuildInputs = [
        pkgs.stdenv.cc
      ]
      ++ hostArgs.nativeBuildInputs
      ++ [
        toolchain
        pkgs.cargo-deny
        pkgs.ast-grep
        devBin
        pkgs.prettier
        pkgs.nodejs
        pkgs.typescript
      ];
      buildInputs = hostArgs.buildInputs;
      # The server build script now links the host compiler, including native
      # decoding dependencies. Cargo executes it before any output fixup.
      LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath [ pkgs.openssl pkgs.dav1d ];
      JAUNDER_PRODUCT_CARGO_HOME = "${appOfflineCargoHome}";
      JAUNDER_TOOLS_CARGO_HOME = "${toolsOfflineCargoHome}";
    }
    ''
      # Code checks retain their complete non-Markdown source population.
      cp --no-preserve=mode -r ${staticCodeSrc} src
      cd src
      # Residual Code verdicts; Rust-format and TypeScript have separate leaves,
      # while Clippy is requested once below through its own aggregate.
      dev static prettier-end2end --sandbox
      dev static prettier-css --sandbox
      dev static ast-grep-tests --sandbox
      dev static no-full-reload --sandbox
      dev static cargo-deny --sandbox
      dev static tools-cargo-deny --sandbox
      test -e ${self.checks.${system}.clippy-aggregate}
      touch $out
    '';
# Doctests: the one suite nextest structurally cannot run, so the
# `coverage` check above never sees them (#763). The producer runs
# `cargo test --workspace --doc` AND reconciles what ran against the
# fences the scanner finds in the source, in both directions — running
# alone would inherit every way a doctest population silently shrinks
# (a cfg gate, an unrecognized info string, a crate out of reach).
#
# `--workspace` is load-bearing, not incidental: package-scoping to
# `-p common -p macros` drops the three `#[cfg(feature = "sanitize")]`
# fences in `common/src/render.rs`, because nothing in that package set
# enables the feature. Under `--workspace`, unification enables it via
# `storage`. The invocation is pinned by a unit test in the doctests crate.
#
# `--doc` runs OUTSIDE any llvm-cov instrumentation, so no profraw from
# these tests reaches the coverage profile: doctests deliberately do not
# feed the ADR-0050 coverage gate (`llvm-cov --doctests` is unstable).
doctests = craneLib.mkCargoDerivation (
  hostArgs
  # Doctest output comes from rustdoc/libtest diagnostics and the
  # fence reconciler, not DWARF. Keep the override local so manual
  # `cargo test --doc` remains fully debuggable.
  // leanDevAndTestProfile
  // {
    cargoArtifacts = cargoArtifactsTest;
    pname = "jaunder-doctests";
    nativeBuildInputs = hostArgs.nativeBuildInputs ++ [ doctestsBin ];
    buildPhaseCargoCommand = ''
      export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath [ pkgs.openssl pkgs.dav1d ]}:''${LD_LIBRARY_PATH:-}"
      mkdir -p emit-out
      # The producer always exits 0 after writing emit-out/status.json;
      # the direct `dev` workflow gates through doctests-gate.
      doctests emit --out emit-out
    '';
    installPhaseCommand = ''
      mkdir -p $out
      cp emit-out/status.json $out/status.json
      cp -r emit-out/diagnostics $out/diagnostics
    '';
  }
);
# The consumer that actually fails, mirroring `coverage-gate`. Named
# `jaunder-doctests-gate` for symmetry with its producer.
doctests-gate =
  pkgs.runCommand "jaunder-doctests-gate"
    {
      nativeBuildInputs = [ pkgs.jq ];
    }
    ''
      cat ${self.checks.${system}.doctests}/status.json
      # Match DoctestStatus's optional defaults, but accept only a single,
      # supported success object with no contradictory failure evidence.
      if ! jq -e -s '
        length == 1 and (.[0] |
          type == "object" and
          ((keys - ["category", "violations", "infra_detail"]) | length == 0) and
          .category == "ok" and
          ((has("violations") | not) or .violations == []) and
          .infra_detail == null)
      ' ${self.checks.${system}.doctests}/status.json; then
        echo "doctest gate failed: invalid or non-ok status" >&2
        exit 1
      fi
      touch $out
    '';
    }
  );
}
