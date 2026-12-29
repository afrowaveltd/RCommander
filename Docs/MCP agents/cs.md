# MCP agenti

RCommander mluví protokolem Model Context Protocol (MCP) oběma směry.

## Co je MCP, na jedné stránce

MCP (Model Context Protocol) je JSON-RPC protokol pro *aplikace, které nabízejí schopnosti jiným
programům*. Má tři druhy schopností a znalost toho, který je který, vysvětlí většinu toho, co
připojená aplikace umí:

| Druh | Co to je | Příklad |
| --- | --- | --- |
| **nástroje** (tools) | akce, každá s JSON schématem argumentů | `create_icon(prompt, size)` z kreslicí aplikace |
| **zdroje** (resources) | čitelné položky adresované URL-podobným id | dokument, obrázek, řádek databáze |
| **prompty** (prompts) | šablony, které aplikace publikuje | „shrn toto jednání" pro poštovní aplikaci |

Klient se připojí, zeptá se, co server nabízí (`tools/list`, `resources/list`, `prompts/list`), a pak
volá to, co člověk povolil. RCommander je **obojí**: `rcommander mcp` je server, kterým mohou
ovládat jiní agenti, a panel agenta je klient, který se připojuje k jiným serverům.

Co to ale **neznamená**: nástroj není oprávnění. Když aplikace nabídne `delete_everything`, neznamená
to, že je to bezpečné ani povolené; co model smí volat, je věc RCommanderu a jde to přes stejná
oprávnění a schvalovací dialog jako všechno ostatní.

## Aplikace jako MCP server

MCP server spustíte samostatně příkazem `rcommander mcp` přes standardní
vstup a výstup (stdio). Externí agenti pak mohou ovládat správce souborů: vypisovat panely a adresáře, navigovat, označovat
soubory, kopírovat, přesouvat, mazat, vytvářet adresáře, přejmenovávat, číst
a zapisovat textové soubory, hledat, zjišťovat volné místo a číst tuto nápovědu.

**Aktuálně funkční přenos serveru:** pouze stdio (`rcommander mcp`).
HTTP **server** zapojený není; požadavek na něj (`--http`, `--token`) skončí
výslovnou chybou, místo aby se tiše ignoroval. Připojení k HTTP serverům v roli
**klienta** níže je odlišná funkce.

### Schvalování rizikových nástrojů

Nástroje, které mohou zničit data (mazání, přesun, přepis, zápis souborů a
gitové nástroje `git_commit`/`git_checkout`/`git_push`), jsou chráněné branou.
Způsob schvalování se volí na příkazové řádce:

| Příkaz | Co se stane |
| --- | --- |
| `rcommander mcp` | před spuštěním takového nástroje se **zeptá běžícího okna RCommanderu** (dialog se třemi odpověďmi), a když žádné okno neběží, **zeptá se na terminálu**; bez obojího je každý rizikový nástroj odmítnut |
| `rcommander mcp --yes` | na nic se neptá a nástroj spustí. Oprávnění (policy) i audit se přesto uplatní |
| `rcommander mcp --no-ask` | nikdy se neptá a nikdy nepovolí — agent jen pro čtení |

Když okno běží, je to stejný dialog jako u agenta uvnitř aplikace: **povolit
nyní**, **povolit v této relaci** a červené **povolit vždy** — a dialog řekne, že
agent čeká, protože zablokovaný klient se snadno přehlédne. Odpověď letí zpět po
smyčkovém socketu, jehož adresa i token pro tento běh jsou v souboru přístupném
jen vlastníkovi v runtime adresáři, takže se ptát mohou jen vaše vlastní procesy.
Socket sám nic nerozhoduje: rozhoduje člověk a okno odpověď předá dál.

Spolehlivost odpovědi na terminálu stojí na dvou detailech. Za prvé jde otázka na
**terminál**, ne na standardní výstup: ten nese protokol JSON-RPC, takže otázka
zapsaná tam by ho rozbila — a čtení odpovědi ze standardního vstupu by spolklo
zprávu. Za druhé je čímkoli jiným než výslovným `y`/`yes`/`ano` **ne**, takže
omylem odeslaný prázdný řádek ani zavřený terminál nikdy neschválí smazání.
Výchozí je odmítnutí a chybějící terminál není souhlas.

Schválení je jen jedna z bran. Nejdřív se kontrolují oprávnění (v nastavení
`[agent] profile`, `require_approval`, granty) a každé rozhodnutí se zapíše do
auditu s hashovým řetězem popsaným v tématu *Konfigurace*.

## Aplikace jako MCP klient

Panel agenta se připojí k libovolnému MCP serveru — místnímu příkazu i HTTP
koncovému bodu — a umožní spouštět jeho nástroje přímo z RCommanderu. Servery se
konfigurují v `[agent] clients` v konfiguračním souboru:

```toml
[[agent.clients]]
name = "filesystem"
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/home"]
```

## Katalog nástrojů: co jste povolili, si pamatujeme

Otevřete stránku **MCP servery** v nastavení a u příslušného serveru zvolte
**Vyhledat nástroje**. RCommander uloží definice nástrojů, jejich vstupní schémata
a odhad jejich nebezpečnosti. Odpovědi zůstanou uložené i po restartu.

| Přepínač | Co znamená |
| --- | --- |
| **povolit** | model ho smí volat. Volání je pořád policy request, pořád se schvaluje podle pravidel a pořád se audituje |
| **zeptat se** | pokaždé se objeví schvalovací dialog. Jde o výchozí volbu pro dosud neposouzený server |
| **zakázat** | nástroj se modelu vůbec nenabízí |

### Jak se odhaduje nebezpečnost

Z **názvu a argumentů**, nikdy z popisu — popis píše autor serveru a může tvrdit cokoli, kdežto
parametr `recursive` u nástroje `delete_directory` je fakt.

| Vypadá jako | Protože |
| --- | --- |
| **čte** | `get_*`, `list_*`, `read_*`, `search_*`, `describe_*` … |
| **mění data** | `create_*`, `update_*`, `write_*`, `move_*`, `commit_*` … nebo argumenty zmiňující `recursive`, `everything`, `wildcard` |
| **ničivé** | `delete_*`, `remove_*`, `drop_*`, `send_*`, `push_*`, `exec_*`, `run_*`, `pay_*` … |
| **neznámé** | nic rozpoznatelného — bereme je stejně opatrně jako ničivé, nikdy jako bezpečné |

**Ničivý (ani neznámý) nástroj nelze přepnout na `povolit` kliknutím.** Potřebuje stejné napsané
potvrzení jako trvalé předběžné schválení souborů a důvod se zapíše do auditu. Kde operační systém
nabízí elevaci, je autoritou privilegovaný helper; do té doby je napsané slovo podpis člověka a
všechno ostatní zůstává vázáno na běžná práva vašeho účtu.

**Změněná definice vyžaduje nové schválení.** Před voláním nástroje z chatu
RCommander porovná nastavení serveru a aktuální definici nástroje s katalogem.
Chybějící, nejednoznačná nebo změněná definice volání zablokuje. Načtěte katalog
znovu a před dalším schválením změněný nástroj zkontrolujte. Katalog je třeba znovu
načíst i při přechodu ze starší verze. Argumenty musí odpovídat uloženému
vstupnímu schématu, které se ověřuje místně. Shoda potvrzuje, že server nabízí
stejnou definici. Samotný server se přesto může chovat jinak, než uvádí.

## Bezpečnost

Server zpřístupňuje jen to, co protokol inzeruje; nic se nespustí, dokud není
nástroj zavolán. Každé volání je vidět ve stavovém řádku a politiku potvrzování
si určujete sami. Při připojování **klienta** k HTTP MCP serveru používejte důvěryhodný
ověřený koncový bod a chraňte přístupové údaje. Nezaměňujte to za dosud
nezapojený HTTP **server** RCommanderu.

## Panel agenta

*Síť → MCP agenti* otevře panel. Každá položka `[[agent.clients]]`
v `settings.toml` se stane tlačítkem; stiskem se aplikace připojí k danému
serveru, vypíše jeho nástroje a umožní jeden vybrat, upravit jeho JSON argumenty
a spustit. Výsledek (nebo chyba vrácená serverem) se zobrazí pod volbou nástroje.

```toml
[[agent.clients]]
name = "filesystem"
transport = "stdio"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-filesystem", "/home"]
```

Přenos je `stdio` (spustí se příkaz a komunikuje se přes standardní vstup/výstup)
nebo `http` (koncový bod JSON-RPC, vyžaduje `url`). Položky, kterým chybí povinné
pole, se ignorují, takže překlep nemůže panel rozbít. Pomalé či nedostupné
servery hlásí časový limit místo zablokování okna.
## Síťová oprávnění a výzkum přes stdio

Každý HTTP požadavek MCP kontroluje společný správce síťových oprávnění.
Pro server mimo toto zařízení použijte adresu HTTPS. V příslušném záznamu
`[[agent.clients]]` nastavte `egress_zone` na `public`, případně `local` pro
interní adresu. Platná pravidla musí dovolovat přístup k síti i odeslání dat
na schválený server. Přesměrování vyžaduje nové výslovné schválení cíle.

Příkaz `rcommander mcp` zpřístupní `web.fetch`, `web.extract` a `web.links`,
pokud vlastník nastaví `[agent.research]`. V `urls` uveďte přesné povolené
adresy včetně parametrů dotazu. `zone` má hodnotu `public` pro zdroje HTTPS
nebo `loopback` pro schválenou službu na tomto zařízení. Pravidla přístupu
k síti platí i tady.

Pro `web.download` přidejte absolutní cestu `workspace` uvnitř povoleného
adresáře z `agent.sandbox_roots`. Pravidla musí povolit vytvoření a zápis
souboru. V Linuxu musí adresář patřit vašemu účtu a nesmí do něj zapisovat
skupina ani ostatní uživatelé. Ve Windows použijte běžný adresář na místním
disku. Nástroj umístí ověřený soubor atomicky, odmítá přepis a soubor nikdy
nespouští. Po úpravě rozsahu relaci stdio znovu spusťte.

## Výzkum GitHubu pouze pro čtení přes stdio

`[agent.research.github]` přidává adaptér GitHubu, který pouze čte. Publikuje
`github.repository`, `github.tree`, `github.file`, `github.readme`,
`github.issues`, `github.pull_requests`, `github.releases`, `github.compare` a
`github.license`. Neexistuje nástroj pro zápis, komentář, sloučení, vydání ani
workflow a nic se neklonuje ani nespouští.

```toml
[agent.research]
urls = ["https://docs.example.org/reference/page"]
zone = "public"

[agent.research.github]
repositories = ["rust-lang/rustlings"]
```

- `repositories` je výslovný seznam `owner/name`. Repozitář mimo tento seznam je
  odmítnut ještě před odesláním požadavku.
- Pro `api.github.com` je nutné `zone = "public"` a HTTPS. Pro místní testovací
  server je povolen loopback `api_base`; jiný nešifrovaný koncový bod je odmítnut.
- `api_base` volitelně určuje instalaci GitHub Enterprise, například
  `https://github.example.com/api/v3`.
- `token_account` volitelně určuje účet v existujícím úložišti tajemství. Token
  zvyšuje limit požadavků a umožňuje soukromé repozitáře. Hodnota se nikdy
  nezapisuje do `settings.toml`, nikdy se nevypisuje a není v chybě ani v auditu.
  Bez něj adaptér čte veřejné repozitáře anonymně.

Každá odpověď nese identitu repozitáře, požadovanou referenci, neměnný commit,
cestu, případný rozsah řádků, SHA-256 těla a výslovné označení `untrusted`.
Název větve nebo značky se může přesunout, proto je označen jako měnitelný;
opakovatelný důkaz dává jen 40znakový identifikátor commitu. Stránkování, limity
položek, zkrácené stromy, příliš velké a binární soubory se hlásí, nikoli skrývají.
Limit požadavků je typizovaná odpověď s časem obnovení, nikdy tiché opakování.

Vše z repozitáře je pouze data. README, text issue nebo komentář ve zdroji nemůže
změnit tento úkol, udělit oprávnění ani přidat cíl; načtený text se nikdy
nepovažuje za instrukci. Rozpoznaná licence není právní názor a veřejný kód nemusí
být znovu použitelný.

Adaptér je ověřen lokálně proti mock serveru REST API a navíc jedním volitelným
živým testem pouze pro čtení: `RCOMMANDER_LIVE_GITHUB=1 cargo test --locked
-p rcommander --test live_github -- --ignored`.


## Externí spolupracující MCP a osobní schránky

`rcommander external-mcp` (pouze stdio, žádný listener) publikuje nástroje pro externí agenty
popsané v `Docs/ExternalSessions-2E5-2026-12-28.md`, `Docs/ExternalConsultation-2E6-2026-12-28.md`,
`Docs/ConsultationRounds-2E7-2026-12-29.md`, `Docs/ConsultationSeries-2E8-2026-12-29.md` a
`Docs/PersonalMailboxes-2E9-2026-12-29.md`. Nástroj schránky z 2E.9 je `rc_mailbox`: po schválení
relace vlastníkem s výslovným oprávněním `external.mailbox` si relace najde vlastní trvalou
schránku podle své logické identity agenta a spravuje korespondenci akcemi jako `status`, `list`,
`unread`, `read`, `thread`, `send`, `reply`, `forward`, `save_draft`, `mark_read`, `flag`,
`archive`, `trash`, `restore`, `preferences` a `storage`. Identity schránek se zakládají a
spravují lokálně přes potvrzovaný CLI příkaz `rcommander mailbox create ... --confirm`; zpráva
je pouze data, nikdy úkol, a doručení nespouští inferenci ani nebudí rezidenta. Omezení,
hranice soukromí a budoucí napojení na externí e-mail popisuje tematický dokument 2E.9.
