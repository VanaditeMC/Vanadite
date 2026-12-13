# Commands and permissions

Players see, tab-complete and run only the commands they are allowed to use. The console
may run every command; a leading `/` is optional there.

## Commands

| Command | Default level | Notes |
| --- | --- | --- |
| `/help [command]`, `/?` | 0 | Lists the commands you may use. |
| `/list` | 0 | |
| `/msg <targets> <message>`, `/tell`, `/w` | 0 | |
| `/me <action>` | 0 | |
| `/tps` | 0 | TPS and MSPT of the last 100 ticks. |
| `/seed` | 2 | |
| `/gamemode <mode> [targets]` | 2 | Also allows the F3+F4 game mode switcher. |
| `/defaultgamemode <mode>` | 2 | Applies to new players until the server restarts. |
| `/tp`, `/teleport` | 2 | `/tp <x y z>`, `/tp <player>`, `/tp <targets> <x y z>`, `/tp <targets> <player>`. |
| `/give <targets> <item> [count]` | 2 | Fills existing stacks first, then empty slots. |
| `/clear [targets] [item]` | 2 | |
| `/time set\|add\|query ...` | 2 | `set day/noon/night/midnight/<time>`; times accept `t`, `s` and `d` suffixes. |
| `/kill [targets]` | 2 | Players only. |
| `/experience`, `/xp` | 2 | `add` or `set` with targets, amount and optional `points` or `levels`. Use `query` with a player and unit. |
| `/enchant <targets> <enchantment> [level]` | 2 | Checks held items, level and conflicts. Only some enchantments have gameplay effects. |
| `/weather <clear\|rain\|thunder> [duration]` | 2 | Overworld weather. |
| `/gamerule <rule> [value]` | 2 | Boolean rules are `advance_time`, `advance_weather`, `keep_inventory`, `natural_health_regeneration` and `spawn_mobs`. Integer `random_tick_speed` accepts 0–255. |
| `/summon <entity> [x y z]` | 2 | Cow, sheep, chicken, pig or zombie in a loaded chunk. |
| `/say <message>` | 2 | |
| `/setworldspawn [x y z]` | 2 | |
| `/kick <targets> [reason]` | 3 | |
| `/ban <players> [reason]`, `/pardon <player>` | 3 | Offline players can be banned once they have joined before. |
| `/ban-ip <address\|player> [reason]`, `/pardon-ip <address>` | 3 | |
| `/banlist [players\|ips]` | 3 | |
| `/whitelist on\|off\|list\|reload\|add\|remove` | 3 | Operators can always join. |
| `/op <players>`, `/deop <players>` | 3 | `/op` grants level 4. Lower levels can be set in `ops.toml`. |
| `/vanadite version\|status\|reload` | 3 | `reload` re-reads the four access files below. |
| `/save-all` | 4 | |
| `/stop` | 4 | |

Coordinates may be absolute (`100 64 -20`) or relative (`~ ~1 ~`). Whole-number `x` and `z`
values target the centre of the block. Local coordinates (`^`) are not supported yet.

Targets are player names or the selectors `@s`, `@p`, `@a`, `@r` and `@e`. The selector implementation
currently restricts `@e` to players. Selector arguments such as
`@a[distance=..10]` are not supported yet. Items are given by name (`stone` or
`minecraft:stone`); item components are not supported yet.

## Access files

All four files live in the server directory, are created on first start and are written by
the commands above. After editing a file by hand, run `/vanadite reload`.

- `ops.toml`: operators with a level from 1 to 4.
- `permissions.toml`: permission groups and per-player permissions.
- `bans.toml`: banned players and IP addresses.
- `whitelist.toml`: the whitelist and whether it is enabled.

## Permission nodes

Every command has the node `vanadite.command.<name>`, for example
`vanadite.command.teleport` or `vanadite.command.gamemode`. A node that is set decides on its
own; otherwise the player's operator level must reach the command's default level.

```toml
[groups.default]          # applies to every player
permissions = ["vanadite.command.tps"]

[groups.moderator]
inherit = ["default"]
permissions = ["vanadite.command.kick", "vanadite.command.teleport"]

[players.Notch]           # player name or UUID
groups = ["moderator"]
permissions = ["-vanadite.command.teleport"]
```

`*` matches every node and `prefix.*` matches every node below `prefix`. A leading `-` denies
the node. Later entries override earlier ones: the `default` group first, then the player's
groups in order, then the player's own permissions.
