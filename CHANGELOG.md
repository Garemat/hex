# Changelog

## [0.2.8](https://github.com/Garemat/hex/compare/v0.2.7...v0.2.8) (2026-12-13)


### Bug fixes

* back off when accept fails and raise hexd's descriptor limit ([#81](https://github.com/Garemat/hex/issues/81)) ([e1d0580](https://github.com/Garemat/hex/commit/e1d0580f4154530ec40dd99af4b901ffd25156be))
* keep sessions that couldn't be restored at start, and retry them ([#88](https://github.com/Garemat/hex/issues/88)) ([8318156](https://github.com/Garemat/hex/commit/8318156835e61bf8667a071d680b4646685651a1))
* let a hook's connection through when it has already exited ([#89](https://github.com/Garemat/hex/issues/89)) ([34979d1](https://github.com/Garemat/hex/commit/34979d1a451491d9a54d30d94059931d33d376e1))
* push a sandbox's commits off the shared usage loop ([#87](https://github.com/Garemat/hex/issues/87)) ([6d3339f](https://github.com/Garemat/hex/commit/6d3339fc86fb38846613f7442c77aa00be948ebc))
* read a command's output while it runs, kill its tree on timeout ([#84](https://github.com/Garemat/hex/issues/84)) ([160ceb0](https://github.com/Garemat/hex/commit/160ceb0b0a1b99426f49adab97e46981828f63ad))
* send big terminal snapshots in pieces and close dead connections ([#79](https://github.com/Garemat/hex/issues/79)) ([1237d23](https://github.com/Garemat/hex/commit/1237d23fd6217dc153aeb975e7de46753dc421da))
* stop a check's whole process tree when it times out ([#85](https://github.com/Garemat/hex/issues/85)) ([9389a10](https://github.com/Garemat/hex/commit/9389a104349230a717a7348872c8254805a995c9))
* time-limit git push, gh, az and the credential manager ([#86](https://github.com/Garemat/hex/issues/86)) ([369d2a9](https://github.com/Garemat/hex/commit/369d2a99bcd5d33786ef517c58871bff3ff2890e))
* write to a session's terminal from its own thread ([#83](https://github.com/Garemat/hex/issues/83)) ([db99493](https://github.com/Garemat/hex/commit/db99493d8f7d2c4fdea95a514e9d2d645d2d50f2))

## [0.2.7](https://github.com/Garemat/hex/compare/v0.2.6...v0.2.7) (2026-12-13)


### Bug fixes

* cap hexd's per-client queue, clients and check the socket folder ([#66](https://github.com/Garemat/hex/issues/66)) ([685b748](https://github.com/Garemat/hex/commit/685b748bc4f500844cf9664a685051f2cde6ff46))
* **deps:** move off yanked sha2 and pin-project-lite ([#63](https://github.com/Garemat/hex/issues/63)) ([ef427c8](https://github.com/Garemat/hex/commit/ef427c8f28c2bc2b0a04244c14c8317053759921))
* don't run a sandbox's code on the host when publishing its work ([#61](https://github.com/Garemat/hex/issues/61)) ([cf836bb](https://github.com/Garemat/hex/commit/cf836bb4e4ebf634878543a964f7be1f3368633b))
* don't send an API key in the clear or to a server it isn't for ([#67](https://github.com/Garemat/hex/issues/67)) ([75bb3b8](https://github.com/Garemat/hex/commit/75bb3b82c5e55f3631cc0ab012c2495102b64e2e))
* harden agent launch arguments, read-only roles and the hook path ([#65](https://github.com/Garemat/hex/issues/65)) ([eb8df05](https://github.com/Garemat/hex/commit/eb8df056126a9f003966099ce41b4de4758e2981))
* make hexd's Windows pipe owner-only and check its peer's user ([#64](https://github.com/Garemat/hex/issues/64)) ([672dff5](https://github.com/Garemat/hex/commit/672dff5fa2d1c68717dac8ecb1fc0a7a8a8ff244))
* refuse control characters in text typed into agent sessions ([#58](https://github.com/Garemat/hex/issues/58)) ([e3146f5](https://github.com/Garemat/hex/commit/e3146f58f931310374c5d6154d1f66b63321642c))
* stop terminal links reaching other computers and programs ([#59](https://github.com/Garemat/hex/issues/59)) ([2be8877](https://github.com/Garemat/hex/commit/2be8877cb90a6b7604b58ac94d97d941649cf85c))

## [0.2.6](https://github.com/Garemat/hex/compare/v0.2.5...v0.2.6) (2026-12-12)


### Bug fixes

* start the macOS release build as its own run ([#54](https://github.com/Garemat/hex/issues/54)) ([e878870](https://github.com/Garemat/hex/commit/e878870d6ddf78d7fe14bd0cdee342d59efe403e))

## [0.2.5](https://github.com/Garemat/hex/compare/v0.2.4...v0.2.5) (2026-12-12)


### Bug fixes

* stop a Docker sandbox redirecting host git to its own config ([#51](https://github.com/Garemat/hex/issues/51)) ([0642c61](https://github.com/Garemat/hex/commit/0642c61e92dc2904b6b8a546ee7b863654317b07))
