{ self, nixpkgs }:
let
  interactiveTestingVmSystem = "x86_64-linux";
  postgresTestingVmSystem = "x86_64-linux";
  # Part of the canonical e2e-server env-var set that the VM systemd unit and
  # the host `dev e2e-local` driver both source (names shared, values
  # per-environment). The host's full list is the environment
  # `tools/dev/dev/e2e_local.py` gives each `jaunder serve`. See issue #249.
  captureEnv = {
    # The single capture-dir contract (#227): the server writes mail.jsonl,
    # websub.jsonl, and diag.log into this dir, and the e2e otel-collector writes
    # separate otel-traces.jsonl (#332) and otel-logs.jsonl (#1743). Spliced into
    # the jaunder.service and otel-collector service envs below; the whole dir is
    # tarred out per combo in e2eRunAndCapture.
    JAUNDER_CAPTURE_DIR = "/var/lib/jaunder/capture";
  };
  e2eOtelCollectorEnv = captureEnv // {
    OTELCOL_GRPC_ENDPOINT = "127.0.0.1:4317";
    OTELCOL_HTTP_ENDPOINT = "127.0.0.1:4318";
  };

  # A DNS host name: at most 253 ASCII characters, dot-separated labels of at
  # most 63 letters, digits or hyphens, each starting and ending with a letter
  # or digit. Instances are keyed by their public host name.
  isDnsHostName =
    lib: value:
    value != null
    && (
      let
        labels = lib.splitString "." value;
        validLabel =
          label:
          builtins.stringLength label <= 63
          && builtins.match "^[A-Za-z0-9]([A-Za-z0-9-]*[A-Za-z0-9])?$" label != null;
      in
      builtins.stringLength value <= 253 && builtins.all validLabel labels
    );

  # The directory and socket an instance listens on by default. The module
  # owns this directory; a custom `unix:` bind brings its own.
  instanceSocketDir = name: "/run/jaunder/${name}";
  defaultInstanceBind = name: "unix:${instanceSocketDir name}/jaunder.sock";

  jaunderModule =
    {
      lib,
      pkgs,
      config,
      ...
    }:
    let
      cfg = config.services.jaunder;
      enabledInstances = lib.filterAttrs (_: instance: instance.enable) cfg.instances;
      enabled = lib.attrValues enabledInstances;
      enabledKeys = lib.attrNames enabledInstances;
      enabledNames = map (instance: instance.name) enabled;
      # Checked by the option type, not an assertion: NixOS aborts, uncatchably,
      # on a user name of 32 or more characters as soon as it sees one.
      systemUserName =
        lib.types.addCheck (lib.types.strMatching "[a-z_][a-z0-9_-]*") (value: builtins.stringLength value <= 31)
        // {
          description = "system user name ([a-z_][a-z0-9_-]*, at most 31 characters; set `name` explicitly when the one derived from the host name does not fit)";
        };
      instanceModule =
        { name, config, ... }:
        {
          options = {
            enable = lib.mkEnableOption "this Jaunder instance";

            name = lib.mkOption {
              type = systemUserName;
              default = "jaunder-" + lib.replaceStrings [ "." ] [ "-" ] (lib.toLower name);
              defaultText = lib.literalExpression ''"jaunder-" + <host name, lowercased, dots replaced by hyphens>'';
              description = "The instance's system user, group, systemd unit, state directory (/var/lib/<name>) and, on PostgreSQL, its role and database.";
            };

            package = lib.mkOption {
              type = lib.types.package;
              default = self.packages.${pkgs.stdenv.hostPlatform.system}.jaunder;
              defaultText = lib.literalExpression "self.packages.\${system}.jaunder";
              description = "The Jaunder build the instance runs.";
            };

            bind = lib.mkOption {
              type = lib.types.str;
              default = defaultInstanceBind config.name;
              defaultText = lib.literalExpression ''"unix:/run/jaunder/<name>/jaunder.sock"'';
              description = "Listen address passed via JAUNDER_BIND: `unix:<absolute path>` or a TCP address.";
            };

            db = lib.mkOption {
              type = lib.types.str;
              default = "sqlite:./data/jaunder.db";
              description = "Database URL passed to jaunder via JAUNDER_DB.";
            };

            prod = lib.mkOption {
              type = lib.types.bool;
              default = false;
            };

            trustedProxies = lib.mkOption {
              type = lib.types.listOf lib.types.str;
              default = [ ];
              description = "Proxy addresses or CIDRs trusted to supply forwarding headers; `unix` trusts Unix-socket peers.";
            };

            socketGroup = lib.mkOption {
              type = lib.types.str;
              default = config.name;
              defaultText = lib.literalExpression "<name>";
              description = "Group allowed to connect to the default socket: the proxy's group.";
            };
          };
        };
      removedOption =
        option:
        lib.mkRemovedOptionModule [ "services" "jaunder" option ]
          "Declare each instance under services.jaunder.instances.<host name>; see docs/deployment.md.";
    in
    {
      imports = map removedOption [ "enable" "package" "bind" "db" "prod" "trustedProxies" ];

      options.services.jaunder.instances = lib.mkOption {
        type = lib.types.attrsOf (lib.types.submodule instanceModule);
        default = { };
        description = "Jaunder instances on this host, keyed by public host name. Each runs as its own user with its own state, database and unit.";
      };

      config = lib.mkIf (enabled != [ ]) {
        assertions = [
          {
            assertion = builtins.all (isDnsHostName lib) enabledKeys;
            message = "services.jaunder.instances keys must be DNS host names: at most 253 ASCII characters, dot-separated nonempty labels of at most 63 ASCII letters, digits, or hyphens, each starting and ending with a letter or digit.";
          }
          {
            assertion = lib.allUnique enabledNames;
            message = "Enabled services.jaunder.instances must have distinct names; set `name` explicitly on one of them.";
          }
        ];

        users.groups = lib.listToAttrs (map (instance: lib.nameValuePair instance.name { }) enabled);

        users.users = lib.listToAttrs (
          map (
            instance:
            lib.nameValuePair instance.name {
              isNormalUser = true;
              group = instance.name;
              home = "/var/lib/${instance.name}";
              createHome = true;
              packages = [ instance.package ];
              shell = pkgs.bashInteractive;
            }
          ) enabled
        );

        # The setgid directory hands the socket the proxy's group, and the
        # unit's UMask leaves it group-writable, so only that group can connect.
        systemd.tmpfiles.settings."10-jaunder-sockets" =
          let
            socketInstances = builtins.filter (instance: instance.bind == defaultInstanceBind instance.name) enabled;
          in
          lib.optionalAttrs (socketInstances != [ ]) (
            {
              "/run/jaunder".d = {
                mode = "0755";
                user = "root";
                group = "root";
              };
            }
            // lib.listToAttrs (
              map (
                instance:
                lib.nameValuePair (instanceSocketDir instance.name) {
                  d = {
                    mode = "2750";
                    user = instance.name;
                    group = instance.socketGroup;
                  };
                }
              ) socketInstances
            )
          );

        systemd.services = lib.listToAttrs (
          map (
            instance:
            lib.nameValuePair instance.name {
              description = "Jaunder (${instance.name})";
              wantedBy = [ "multi-user.target" ];
              after = [ "network.target" ];
              environment = {
                JAUNDER_BIND = instance.bind;
                JAUNDER_DB = instance.db;
              }
              // lib.optionalAttrs (instance.trustedProxies != [ ]) {
                JAUNDER_TRUSTED_PROXIES = lib.concatStringsSep "," instance.trustedProxies;
              }
              // lib.optionalAttrs instance.prod {
                JAUNDER_ENV = "prod";
              };
              # No `target/site` symlink: the binary embeds its CSR bundle +
              # public assets (#237), so it serves them with no external files.
              preStart = ''
                ${instance.package}/bin/jaunder init --db "$JAUNDER_DB" --skip-if-exists
              '';
              serviceConfig = {
                User = instance.name;
                Group = instance.name;
                StateDirectory = instance.name;
                # systemd's 0755 default would reopen the 0700 home to other
                # instances' users on every start.
                StateDirectoryMode = "0700";
                WorkingDirectory = "%S/${instance.name}";
                # Group-writable files let the setgid socket accept the proxy;
                # the instance's own group holds only its user.
                UMask = "0007";
                ExecStart = "${instance.package}/bin/jaunder serve";
                Restart = "on-failure";
                RestartSec = "2s";
                # Graceful stop takes a final backup; systemd's 90 s default would
                # SIGKILL a large one midway.
                TimeoutStopSec = "15min";
              };
            }
          ) enabled
        );
      };
    };

  mkJaunderStackModule =
    {
      lib,
      pkgs,
      config,
      ...
    }:
    let
      cfg = config.services.jaunder.stack;
      # Fixed trusted policy data needs a native build-platform parser during evaluation.
      collectorPolicy = builtins.fromJSON (builtins.readFile (pkgs.buildPackages.runCommand "jaunder-otel-policy.json" { } ''
        ${pkgs.buildPackages.yq-go}/bin/yq -p=yaml -o=json ${./otel-processors.yaml} > "$out"
      ''));
      nonWhitespace = value: value != null && builtins.match "^[[:space:]]*$" value == null;
      caddyToken = value: builtins.match "^[A-Za-z0-9._-]+$" value != null;
      dnsHostName = isDnsHostName lib;
      normalizedDnsHostName = value: lib.toLower value;
      # Enabled stack instances, keyed by host name, each joined with the
      # minimal-module instance of the same key that it configures.
      stackInstances = lib.mapAttrs (host: stack: {
        inherit host;
        inherit (stack) database;
        instance = config.services.jaunder.instances.${host};
      }) (lib.filterAttrs (_: stack: stack.enable) cfg.instances);
      deployed = lib.attrValues stackInstances;
      active = deployed != [ ];
      servedHosts = builtins.filter dnsHostName (map (entry: entry.host) deployed);
      postgresqlInstances = map (entry: entry.instance.name) (builtins.filter (entry: entry.database == "postgresql") deployed);
      bcryptHash = builtins.match "^\\$2[ab]\\$(0[4-9]|[12][0-9]|3[01])\\$[./0-9A-Za-z]{53}$" cfg.observability.basicAuth.passwordHash != null;
      validUnpaddedBase64 = value:
        let
          length = builtins.stringLength value;
          remainder = length - 4 * builtins.div length 4;
          trailingCharacter = builtins.substring (length - 1) 1 value;
        in
        builtins.match "^[A-Za-z0-9+/]+$" value != null
        && remainder != 1
        && (remainder != 2 || builtins.match "^[AQgw]$" trailingCharacter != null)
        && (remainder != 3 || builtins.match "^[AEIMQUYcgkosw048]$" trailingCharacter != null);
      decodedBase64Length = value:
        let
          length = builtins.stringLength value;
        in
        3 * builtins.div length 4 + (if length - 4 * builtins.div length 4 == 2 then 1 else if length - 4 * builtins.div length 4 == 3 then 2 else 0);
      argon2idParts = builtins.match "^\\$argon2id\\$v=19\\$m=([1-9][0-9]*),t=([1-9][0-9]*),p=([1-9][0-9]*)\\$([A-Za-z0-9+/]+)\\$([A-Za-z0-9+/]+)$" cfg.observability.basicAuth.passwordHash;
      argon2idHash =
        argon2idParts != null
        && (let
          memoryCost = builtins.fromJSON (builtins.elemAt argon2idParts 0);
          parallelism = builtins.fromJSON (builtins.elemAt argon2idParts 2);
          salt = builtins.elemAt argon2idParts 3;
          hash = builtins.elemAt argon2idParts 4;
        in
        memoryCost >= 8 * parallelism
        && validUnpaddedBase64 salt
        && decodedBase64Length salt >= 8
        && validUnpaddedBase64 hash
        && decodedBase64Length hash >= 4);
      observabilityHostName = if dnsHostName cfg.observability.hostName then normalizedDnsHostName cfg.observability.hostName else "invalid-observability-host.invalid";
      fileAuth = cfg.observability.basicAuth.credentialsFile != null;
      managedFileAuth = fileAuth && dnsHostName cfg.observability.hostName;
      hashAlgorithm = if fileAuth then cfg.observability.basicAuth.credentialsFileAlgorithm else if bcryptHash then "bcrypt" else "argon2id";
      # Caddy writes JSON log files the Collector tails and parses into fields
      # (docs/adr/0290-caddy-structured-log-files.md).
      victoriaLogsOtlpEndpoint = "http://127.0.0.1:9428/logs/insert/opentelemetry/v1/logs";
      caddyLogDir = config.services.caddy.logDir;
      caddyLogFile = name: ''
        output file ${caddyLogDir}/${name} {
          mode 0640
        }
        format json
      '';
      caddyAccessLog = host: "access-${host}.log";
      caddyLogFiles = map (name: "${caddyLogDir}/${name}") (
        [ "caddy.log" ]
        ++ map (host: caddyAccessLog (normalizedDnsHostName host)) servedHosts
        ++ lib.optional (dnsHostName cfg.observability.hostName) (caddyAccessLog observabilityHostName)
      );
      observabilityIngress = lib.optionalString (dnsHostName cfg.observability.hostName) ''
        # The stores remain credential-free on loopback; this is their only remote access path.
        basic_auth ${hashAlgorithm} {
          ${if fileAuth then "import {$CREDENTIALS_DIRECTORY}/jaunder-observability" else "${cfg.observability.basicAuth.username} ${cfg.observability.basicAuth.passwordHash}"}
        }
        reverse_proxy /metrics* 127.0.0.1:8428
        reverse_proxy /logs* 127.0.0.1:9428
        reverse_proxy /traces* 127.0.0.1:10428
      '';
    in
    {
      imports = [ jaunderModule ] ++ map (option:
        lib.mkRemovedOptionModule [ "services" "jaunder" "stack" option ]
          "Enable each host under services.jaunder.stack.instances.<host name>; see docs/deployment.md."
      ) [ "enable" "hostName" "database" ];

      options.services.jaunder.stack = {
        instances = lib.mkOption {
          type = lib.types.attrsOf (lib.types.submodule {
            options = {
              enable = lib.mkEnableOption "serving this host's Jaunder instance through the stack";
              database = lib.mkOption {
                type = lib.types.enum [ "sqlite" "postgresql" ];
                default = "sqlite";
                description = "Database managed by the stack for this instance.";
              };
            };
          });
          default = { };
          description = "Hosts the stack serves, keyed by public host name. Each enables and configures the services.jaunder.instances entry of the same name; the shared Caddy, Collector and stores run while any is enabled.";
        };
        observability = {
          hostName = lib.mkOption {
            type = lib.types.nullOr lib.types.str;
            default = null;
            description = "Optional HTTPS operator host for the loopback observability UIs.";
          };
          basicAuth = {
            credentialsFile = lib.mkOption {
              type = lib.types.nullOr (lib.types.addCheck lib.types.str (value:
                builtins.isString value && lib.hasPrefix "/" value
                && builtins.match ".*[[:cntrl:]].*" value == null
                && builtins.all (character: !lib.hasInfix character value) [ "*" "?" "[" "]" ]));
              default = null;
              description = ''
                Absolute runtime filename (not a Nix path or glob), read by systemd into Caddy's private credential copy. Requires systemd >=260.
                Supply Caddy basic_auth account entries (username hashed-password), using hashes for credentialsFileAlgorithm.
                Generate hashes with caddy hash-password through stdin; see https://caddyserver.com/docs/caddyfile/directives/basic_auth and https://caddyserver.com/docs/command-line#caddy-hash-password.
                Contents are trusted operator configuration; native Caddy parsing/provisioning applies. An empty file can activate deny-all authentication, and malformed hash internals are not necessarily rejected at startup.
              '';
            };
            credentialsFileAlgorithm = lib.mkOption {
              type = lib.types.enum [ "bcrypt" "argon2id" ];
              default = "bcrypt";
              description = "Hash algorithm for credentialsFile entries; inline hashes retain algorithm inference.";
            };
            username = lib.mkOption {
              type = lib.types.str;
              default = "";
              description = "Basic Auth username for the optional observability host.";
            };
            passwordHash = lib.mkOption {
              type = lib.types.str;
              default = "";
              description = "bcrypt or Argon2id password hash for the optional observability host.";
            };
          };
        };
      };

      # The per-instance units sit in their own block: this one already
      # defines systemd.services attributes by path.
      config = lib.mkIf active (lib.mkMerge [
      {
        assertions = [
          {
            jaunderStack = true;
            assertion = builtins.all (entry: dnsHostName entry.host) deployed;
            message = "services.jaunder.stack.instances keys must be DNS hostnames: at most 253 ASCII characters, dot-separated nonempty labels of at most 63 ASCII letters, digits, or hyphens, each starting and ending with a letter or digit.";
          }
          {
            jaunderStack = true;
            assertion = lib.allUnique (map normalizedDnsHostName servedHosts);
            message = "services.jaunder.stack.instances host names must be distinct after DNS case normalization.";
          }
          {
            jaunderStack = true;
            # The Caddy upstream is the default socket path.
            assertion = builtins.all (entry: entry.instance.bind == defaultInstanceBind entry.instance.name) deployed;
            message = "services.jaunder.instances.<host>.bind must keep its default socket path for a host the stack serves.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || dnsHostName cfg.observability.hostName;
            message = "services.jaunder.stack.observability.hostName must be a DNS hostname when configured: at most 253 ASCII characters, dot-separated nonempty labels of at most 63 ASCII letters, digits, or hyphens, each starting and ending with a letter or digit.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || fileAuth || nonWhitespace cfg.observability.basicAuth.username;
            message = "services.jaunder.stack.observability.basicAuth.username must be non-whitespace when an observability host is configured.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || fileAuth || caddyToken cfg.observability.basicAuth.username;
            message = "services.jaunder.stack.observability.basicAuth.username must contain only ASCII letters, digits, periods, hyphens, or underscores when an observability host is configured.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || !(builtins.elem (normalizedDnsHostName cfg.observability.hostName) (map normalizedDnsHostName servedHosts));
            message = "services.jaunder.stack.observability.hostName must differ from every services.jaunder.stack.instances host name after DNS case normalization when configured.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || fileAuth || nonWhitespace cfg.observability.basicAuth.passwordHash;
            message = "services.jaunder.stack.observability.basicAuth.passwordHash must be non-whitespace when an observability host is configured.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || fileAuth || bcryptHash || argon2idHash;
            message = "services.jaunder.stack.observability.basicAuth.passwordHash must be a complete $2a$/$2b$ bcrypt or $argon2id$ encoded hash.";
          }
          {
            jaunderStack = true;
            assertion = cfg.observability.hostName == null || !fileAuth || (cfg.observability.basicAuth.username == "" && cfg.observability.basicAuth.passwordHash == "");
            message = "Observability Basic Auth requires exactly one source: credentialsFile with empty inline fields, or a complete inline username/passwordHash pair.";
          }
          {
            jaunderStack = true;
            assertion = !managedFileAuth || lib.versionAtLeast config.systemd.package.version "260";
            message = "Observability credentialsFile requires systemd >=260 for RefreshOnReload=credentials.";
          }
        ];

        systemd.services.caddy.serviceConfig = lib.mkIf managedFileAuth {
          # The public filename is literal, not a systemd specifier expression.
          LoadCredential = [ "jaunder-observability:${lib.replaceStrings [ "%" ] [ "%%" ] cfg.observability.basicAuth.credentialsFile}" ];
          RefreshOnReload = "credentials";
        };

        # Caddy's `mode` is not relied on to fix files that already exist: the
        # NixOS default access log, which the managed vhosts reuse, is 0600.
        systemd.tmpfiles.settings."10-jaunder-caddy-logs" = lib.genAttrs caddyLogFiles (_: {
          z = {
            mode = "0640";
            user = config.services.caddy.user;
            group = config.services.caddy.group;
          };
        });

        networking.firewall.allowedTCPPorts = [ 80 443 ];
        services.caddy = lib.mkIf (servedHosts != [ ]) {
          enable = true;
          logFormat = ''
            ${caddyLogFile "caddy.log"}
            level ERROR
          '';
          virtualHosts = lib.listToAttrs (map (entry:
            let
              host = normalizedDnsHostName entry.host;
            in
            lib.nameValuePair host {
              logFormat = caddyLogFile (caddyAccessLog host);
              extraConfig = ''
                reverse_proxy unix/${instanceSocketDir entry.instance.name}/jaunder.sock {
                  # Caddy owns the X-Forwarded-For chain. Do not let callers
                  # supply a competing Forwarded chain to Jaunder.
                  header_up -Forwarded
                }
              '';
            }
          ) (builtins.filter (entry: dnsHostName entry.host) deployed))
          // lib.optionalAttrs (dnsHostName cfg.observability.hostName) {
            ${observabilityHostName} = {
              logFormat = caddyLogFile (caddyAccessLog observabilityHostName);
              extraConfig = observabilityIngress;
            };
          };
        };

        services.jaunder.instances = lib.mapAttrs (_: entry:
          let
            name = entry.instance.name;
          in
          {
            enable = true;
            prod = true;
            # Caddy is the only peer on the socket.
            trustedProxies = [ "unix" ];
            socketGroup = config.services.caddy.group;
            db = if entry.database == "postgresql" then "postgresql://${name}@localhost/${name}?host=/run/postgresql" else "sqlite:/var/lib/${name}/data/jaunder.db";
          }
        ) stackInstances;

        # Prefixes are native store routes, so collector traffic bypasses Caddy and Basic Auth.
        services.victoriametrics = {
          enable = true;
          listenAddress = "127.0.0.1:8428";
          extraOptions = [ "-http.pathPrefix=/metrics" "-opentelemetry.usePrometheusNaming" ];
        };
        services.victorialogs = {
          enable = true;
          listenAddress = "127.0.0.1:9428";
          extraOptions = [ "-http.pathPrefix=/logs" ];
        };
        services.victoriatraces = {
          enable = true;
          listenAddress = "127.0.0.1:10428";
          extraOptions = [ "-http.pathPrefix=/traces" ];
        };

        # The Collector reads Caddy's group-readable log files and never the
        # host journal; the pinned module otherwise grants systemd-journal.
        systemd.services.opentelemetry-collector.serviceConfig.SupplementaryGroups = lib.mkForce [ config.services.caddy.group ];
        services.opentelemetry-collector = {
          enable = true;
          package = pkgs.opentelemetry-collector-contrib;
          settings = {
            # File offsets and the Caddy export queue survive Collector restarts.
            # The directory is created at runtime: build-time validation runs
            # where the StateDirectory does not exist.
            extensions.file_storage = {
              directory = "/var/lib/opentelemetry-collector/file_storage";
              create_directory = true;
            };
            receivers = {
              otlp.protocols = {
                grpc.endpoint = "127.0.0.1:4317";
                http.endpoint = "127.0.0.1:4318";
              };
              # Only the stack's own Caddy files: operator vhosts sharing the log
              # directory are not shipped. Content present before the first
              # start is not backfilled (default start_at: end).
              "file_log/caddy" = {
                include = caddyLogFiles;
                storage = "file_storage";
                resource."service.name" = "caddy";
                operators = [
                  {
                    type = "json_parser";
                    timestamp = {
                      parse_from = "attributes.ts";
                      layout_type = "epoch";
                      layout = "s.ns";
                    };
                    severity.parse_from = "attributes.level";
                  }
                  {
                    type = "move";
                    from = "attributes.msg";
                    to = "body";
                  }
                ];
              };
            };
            processors = collectorPolicy.processors // { batch = { }; };
            exporters = {
              "otlphttp/victoriametrics".metrics_endpoint = "http://127.0.0.1:8428/metrics/opentelemetry/v1/metrics";
              "otlphttp/victoriatraces".traces_endpoint = "http://127.0.0.1:10428/traces/insert/opentelemetry/v1/traces";
              "otlphttp/victorialogs".logs_endpoint = victoriaLogsOtlpEndpoint;
              # Caddy's file offsets advance before export, so its queue is
              # persisted and retried without a time limit: a store outage
              # delays records until the queue is full instead of dropping them.
              "otlphttp/caddy" = {
                logs_endpoint = victoriaLogsOtlpEndpoint;
                sending_queue.storage = "file_storage";
                retry_on_failure.max_elapsed_time = 0;
              };
            };
            service.extensions = [ "file_storage" ];
            service.pipelines = {
              # Caddy is not a Jaunder source and keeps its own native
              # redaction; the Jaunder privacy policy is not applied to it.
              "logs/caddy" = {
                receivers = [ "file_log/caddy" ];
                exporters = [ "otlphttp/caddy" ];
              };
              metrics = {
                receivers = [ "otlp" ];
                processors = [ "batch" ];
                exporters = [ "otlphttp/victoriametrics" ];
              };
              traces = {
                receivers = [ "otlp" ];
                processors = [ "transform/jaunder_privacy" "batch" ];
                exporters = [ "otlphttp/victoriatraces" ];
              };
              logs = {
                receivers = [ "otlp" ];
                processors = [ "transform/jaunder_privacy" "batch" ];
                exporters = [ "otlphttp/victorialogs" ];
              };
            };
          };
        };

        # Peer authentication: each instance's role is its system user.
        services.postgresql = lib.mkIf (postgresqlInstances != [ ]) {
          enable = true;
          ensureDatabases = postgresqlInstances;
          ensureUsers = map (name: {
            inherit name;
            ensureDBOwnership = true;
          }) postgresqlInstances;
        };
      }
      {
        systemd.services = lib.listToAttrs (map (entry:
          lib.nameValuePair entry.instance.name ({
            environment = {
              JAUNDER_LOG_FORMAT = "json";
              JAUNDER_OTEL_EXPORTER_OTLP_ENDPOINT = "http://127.0.0.1:4317";
              # Tells each instance's signals apart in the shared stores.
              OTEL_RESOURCE_ATTRIBUTES = "service.instance.id=${entry.instance.name}";
            };
          } // lib.optionalAttrs (entry.database == "postgresql") {
            after = [ "postgresql.target" ];
            requires = [ "postgresql.target" ];
          })
        ) deployed);
      }
      ]);
    };

  interactiveTestingVmModule =
    {
      pkgs,
      ...
    }:
    {
      imports = [ self.nixosModules.jaunder ];

      networking.hostName = "jaunder-interactive-testing";
      boot.postBootCommands = ''
        sleep 5
        ${pkgs.systemd}/bin/systemctl --no-pager status jaunder.service || true
        ${pkgs.systemd}/bin/journalctl -u jaunder.service -b --no-pager -n 100 || true
      '';

      virtualisation.vmVariant = {
        virtualisation.graphics = false;
        virtualisation.forwardPorts = [
          {
            from = "host";
            host.port = 2222;
            guest.port = 22;
          }
          {
            from = "host";
            host.port = 3000;
            guest.port = 3000;
          }
        ];
      };

      boot.loader.grub.devices = [ "nodev" ];
      fileSystems."/" = {
        device = "tmpfs";
        fsType = "tmpfs";
      };

      networking.firewall.allowedTCPPorts = [ 3000 ];

      services.jaunder.instances.localhost = {
        enable = true;
        name = "jaunder";
        bind = "0.0.0.0:3000";
      };

      systemd.services.jaunder.environment = captureEnv;

      services.getty.autologinUser = "jaunder";
      security.sudo.wheelNeedsPassword = false;

      users.users.jaunder.extraGroups = [ "wheel" ];
      users.users.jaunder.initialPassword = "jaunder";
      users.users.jaunder.packages = [
        pkgs.postgresql_18
        pkgs.sqlite
      ];

      system.stateVersion = "26.05";
    };

  interactiveTestingVmConfiguration = nixpkgs.lib.nixosSystem {
    system = interactiveTestingVmSystem;
    modules = [ interactiveTestingVmModule ];
  };

  postgresTestingVmModule =
    {
      lib,
      pkgs,
      ...
    }:
    {
      networking.hostName = "jaunder-postgres-testing";

      virtualisation.vmVariant = {
        virtualisation.graphics = false;
        virtualisation.forwardPorts = [
          {
            from = "host";
            host.port = 55432;
            guest.port = 5432;
          }
        ];
      };

      boot.loader.grub.devices = [ "nodev" ];
      fileSystems."/" = {
        device = "tmpfs";
        fsType = "tmpfs";
      };

      networking.firewall.allowedTCPPorts = [ 5432 ];

      services.postgresql = {
        enable = true;
        package = pkgs.postgresql_18;
        ensureDatabases = [ "jaunder" ];
        ensureUsers = [
          {
            name = "jaunder";
            ensureDBOwnership = true;
          }
        ];
        authentication = ''
          local all all trust
          host all all 0.0.0.0/0 trust
          host all all ::0/0 trust
        '';
        settings = {
          listen_addresses = lib.mkForce "*";
        };
        initialScript = pkgs.writeText "jaunder-postgres-init.sql" ''
          ALTER ROLE jaunder WITH LOGIN;
        '';
      };

      environment.systemPackages = [
        pkgs.postgresql_18
      ];

      system.stateVersion = "26.05";
    };

  postgresTestingVmConfiguration = nixpkgs.lib.nixosSystem {
    system = postgresTestingVmSystem;
    modules = [ postgresTestingVmModule ];
  };
in
{
  nixosModules.jaunder = jaunderModule;
  nixosModules.jaunder-stack = mkJaunderStackModule;
  nixosConfigurations.interactive-testing-vm = interactiveTestingVmConfiguration;
  nixosConfigurations.postgres-testing-vm = postgresTestingVmConfiguration;

  appsForSystem =
    { system, pkgs }:
    let
      interactiveTestingVmRunner = pkgs.writeShellApplication {
        name = "interactive-testing-vm";
        text = ''
          echo "HTTP: http://localhost:3000"
          exec ${interactiveTestingVmConfiguration.config.system.build.vm}/bin/run-jaunder-interactive-testing-vm "$@"
        '';
      };

      postgresTestingVmRunner = pkgs.writeShellApplication {
        name = "postgres-testing-vm";
        text = ''
          echo "PostgreSQL: postgres://jaunder@127.0.0.1:55432/jaunder"
          exec ${postgresTestingVmConfiguration.config.system.build.vm}/bin/run-jaunder-postgres-testing-vm "$@"
        '';
      };
    in
    pkgs.lib.optionalAttrs
      (pkgs.stdenv.hostPlatform.isLinux && pkgs.stdenv.hostPlatform.system == interactiveTestingVmSystem)
      {
        interactive-testing-vm = {
          type = "app";
          program = "${interactiveTestingVmRunner}/bin/interactive-testing-vm";
        };
        postgres-testing-vm = {
          type = "app";
          program = "${postgresTestingVmRunner}/bin/postgres-testing-vm";
        };
      };

  internals = {
    inherit captureEnv e2eOtelCollectorEnv;
  };
}
