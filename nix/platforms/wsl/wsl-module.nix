{ config, pkgs, ... }:
{
  nix.settings.experimental-features = [
    "nix-command"
    "flakes"
  ];

  nixpkgs.hostPlatform = system;
  nixpkgs.config.allowUnfree = true;

  system.stateVersion = "26.05";
  system.configurationRevision = inputs.self.rev or inputs.self.dirtyRev or null;

  wsl = {
    enable = true;
    defaultUser = builderKit.user.username;

    # Windows-mounted files should belong to the student, not the retained
    # upstream bootstrap account (UID 1000).
    wslConf.automount.options = "metadata,uid=${toString config.users.users.${builderKit.user.username}.uid},gid=100";
  };

  assertions = [
    {
      assertion = builtins.match "[a-z_][a-z0-9_-]{0,31}" builderKit.user.username != null
        && !(builtins.elem builderKit.user.username [ "root" "nixos" "nobody" ]);
      message = "Builder Kit requires a valid, non-reserved Linux username (not root, nixos, or nobody).";
    }
    {
      assertion = builderKit.user.homeDirectory == "/home/${builderKit.user.username}";
      message = "Builder Kit's Linux home directory must be /home/<username>.";
    }
  ];

  # Keep the upstream account as a recovery path. Explicit UIDs prevent the
  # NixOS-WSL default-user declaration from assigning both accounts UID 1000.
  users.users.nixos = {
    isNormalUser = true;
    uid = 1000;
    home = "/home/nixos";
    extraGroups = [ "wheel" ];
  };

  users.users.${builderKit.user.username} = {
    isNormalUser = true;
    uid = 1001;
    description = builderKit.user.fullName;
    home = builderKit.user.homeDirectory;
    shell = pkgs.zsh;
    extraGroups = [ "wheel" ];
  };

  programs.zsh.enable = true;

  programs.nix-ld.enable = true;

  security.sudo.wheelNeedsPassword = false;

  home-manager.useGlobalPkgs = true;
  home-manager.useUserPackages = true;
  home-manager.backupFileExtension = "builderkit-backup";
  home-manager.extraSpecialArgs = {
    inherit builderKit inputs agentSkills;
  };

  home-manager.users.${builderKit.user.username} = {
    # HOME MANAGER MODULE BODY IS EMBEDDED HERE.
  };
}
