### Fixed — Update

- **A host-wide `cas update` no longer walks network and virtual mounts** — Was: project discovery descended into every directory under the home folder, including macOS `~/OrbStack` (an NFS view of the VM disks, 15,471 directories), which cost about 42 s of every host-wide update. Now: discovery skips any directory it reaches from a parent that is a mount of a non-local filesystem (NFS, SMB, FUSE, or any macOS mount without the local flag); a mount named in `CAS_PROJECT_ROOTS` and projects in the known-repo registry are still scanned.
