{
  description = "Builder Kit generated WSL development environment";

  inputs = {
{{ flake_inputs }}
  };

  outputs = inputs@{ self, nixpkgs, nixos-wsl, home-manager }:
    let
      # BEGIN BUILDER-KIT USER SETTINGS
      builderKit = {
        settingsSchemaVersion = 1;

        user = {
          username = "student";
          homeDirectory = "/home/student";
          fullName = "Builder Kit Student";
          email = "student@example.com";
        };
      };
      # END BUILDER-KIT USER SETTINGS

      # Shared skill content, embedded so no external source files are needed.
      agentSkills =
{{ agent_skills }}
      ;

      supportedSystems = [
        "x86_64-linux"
      ];

      forEachSystem = nixpkgs.lib.genAttrs supportedSystems;
    in
    {
      # BEGIN BUILDER-KIT MANAGED IMPLEMENTATION
      nixosConfigurations =
        let
          configurations = forEachSystem (system:
{{ wsl_configuration }}
          );
        in
        configurations // nixpkgs.lib.mapAttrs' (system: configuration:
          nixpkgs.lib.nameValuePair "${system}-bootstrap" (configuration.extendModules {
            modules = [
              {
                # Create the student environment before changing the launch user.
                wsl.defaultUser = nixpkgs.lib.mkForce "nixos";
              }
            ];
          })
        ) configurations;
      # END BUILDER-KIT MANAGED IMPLEMENTATION
    };
}
