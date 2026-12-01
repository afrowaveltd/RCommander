# Chat s agentem

Chat je rozhovor s jazykovým modelem přímo ve správci souborů, takže se můžete
zeptat na to, na co se právě díváte, aniž byste přepínali okna. Otevřete ho v
**Agent → Chat s agentem** nebo **Zobrazení → Chat s agentem**, případně příkazem `cm_AiChat`.

## Co umí

- Odpověď **proudí**: text se objevuje už během generování. Tlačítko *Zastavit*
  zachová, co už dorazilo, místo aby text zahodilo.
- Transkript je zároveň historie dotazu, takže doplňující otázka („a ten druhý?“)
  vidí všechno, co bylo řečeno před ní.
- *Nový rozhovor* transkript vymaže a začne od začátku.
- `Enter` odešle, `Shift+Enter` přidá řádek — víceřádkové otázky tedy fungují.

## Kopírování kódu a návrat výstupu z terminálu

Po dokončení odpovědi použijte u bloku **Kopírovat kód**. Zkopíruje se
obsah bloku včetně původních mezer a konců řádků. **Kopírovat odpověď**
zkopíruje celou odpověď v Markdownu. Před vložením do terminálu příkaz
zkontrolujte, zejména pokud chat upozorní na více řádků nebo skryté řídicí
znaky. Kopírování funguje i při zakázaném spouštění příkazů agentem.

Příkaz spusťte sami a zkopírujte jeho výstup. Volba **Vložit text ze schránky**
přidá ke konceptu až 16 KiB textu označeného jako nedůvěryhodná data. Text
zkontrolujte, případně upravte a volbou **Odeslat** jej nabídněte k analýze
ověřenému místnímu modelu.

Máte-li už [ToClipboardTool](https://github.com/afrowaveltd/ToClipboardTool),
můžete výstup zároveň zobrazit a zkopírovat příkazem v Bash:

```bash
printf '%s\n' 'service=demo status=ok' | to-clipboard
```

V PowerShellu použijte:

```powershell
Write-Output 'service=demo status=ok' | Out-String | to-clipboard
```

Nástroj přepíše obsah schránky. Zachycený výstup si zkontrolujte po návratu
do chatu pomocí volby **Vložit text ze schránky**.

## V panelu, vedle souborů

Chat může být **v panelu** místo ve vlastním okně — to se hodí, když se rozhovor
týká adresáře, na který se díváte:

- *Agent → Chat v druhém panelu* nebo *Zobrazení → Chat v druhém panelu* (`cm_ChatPane`) dá chat do **pasivního**
  panelu, takže soubory, které jste četli, zůstanou na obrazovce. Panel s chatem
  převezme fokus. Obě volby najdete také v kontextové nabídce prázdné plochy
  souborového panelu. Opakování příkazu z panelu chatu ponechá soubory viditelné.
- `cm_SrcChat` / `cm_TrgChat` ho přepnou v konkrétním panelu.
- **Zobrazit soubory** v hlavičce panelu, v nabídce Agent nebo Zobrazení (pokud
  je chat v panelu otevřený) nebo příkaz `cm_ChatFiles` vrátí seznam — v obou
  panelech najednou, protože dva chat panely by nezbyly žádný seznam souborů.

Seznam se při zobrazení chatu nikam nezahazuje: přepnutí zpět vrátí stejný
adresář, stejný řádek kurzoru i stejné označení, takže otázka na „ten třetí
soubor" vás nepřipraví o místo. Okno i panel mohou být otevřené současně; sdílejí
jeden rozhovor a jeden model.

## Automatický kontext panelů

Model Ollama s místními vahami na smyčkovém připojení může s každým dotazem
dostat aktuální snímek protějšího panelu nebo obou panelů ze samostatného
okna. Snímek zahrnuje povolené místní adresáře, kurzor, označené názvy a nejvýše
24 viditelných položek na panel s názvem, druhem a velikostí. RCommander ověří
oprávnění ke čtení, vynechá odkazy a zkrátí dlouhé názvy. Když by snímek
překročil limit kontextu nebo kvótu modelu, lze odeslat samotný dotaz. Snímek
využívá metadata z výpisu a neuděluje oprávnění k souborům.

Pokud Ollama nepotvrdí místní váhy nebo poskytovatel běží jinde, RCommander
vynechá snímek i dřívější odpovědi, které by mohly obsahovat jeho metadata.
Před sdílením exportu chatu zkontrolujte citlivé názvy v odpovědích.


Metadata panelů neobsahují obsah souborů. Chat může volat pouze objevené a povolené nástroje MCP nabídnuté modelu s podporou nástrojů. Pokud model vypíše volání ve formě XML jako text, RCommander ho nevykoná. Jsou-li nástroje dostupné, jednou požádá o strukturované volání; jinak oznámí omezení. Před požadavkem na obsah souboru nastavte a objevte vhodný souborový nástroj.

## Modely

Při nastaveném katalogu modelů chat používá trasu Chat (nebo Default) nezávisle
na původní nabídce jediného modelu. Pokud trasa neobsahuje povolený místní
textový model s použitelným připojením, první takový model z katalogu se
přidá jako záložní kandidát bez změny uložené trasy. Ostatní úlohy i pořadí
výslovně uvedených modelů zůstávají beze změny. Zakázané modely se nezapínají
a odesílání vzdáleným modelům stále vyžaduje povolení.

Pokud jsou pro chat k dispozici jen původní nastavení jediného poskytovatele,
konverzace používá model vybraný v nabídce. Přidáním připojení pro jinou úlohu
zůstává vybraný místní model v provozu. Starší katalog může převzít uložené
místní připojení a používat vybraný textový model v chatu při zachování limitů
a dřívějších voleb. RCommander podporuje **Ollamu** a ve výchozím nastavení
používá místní adresu.
Adresa poskytovatele určuje, kam se dotazy posílají. Poskytovatel, adresa a model
jsou v souboru nastavení:

```toml
[agent]
provider_kind = "ollama"
provider_url = "http://127.0.0.1:11434"
model = "qwen3:8b"
```

Když není vybraný žádný model, chat to řekne místo tichého selhání: otevřete
nabídku modelů, stiskněte *Znovu vyhledat modely* a nějaký vyberte.

## Nástroje MCP v chatu

Model s podporou volání nástrojů může požádat o nástroj z katalogu MCP.
Při směrování dostane schémata nástrojů pouze model se schopností ToolCalling;
textový model může dál odpovídat na běžné otázky.
RCommander zkontroluje oprávnění a důvěru k nástroji, v případě potřeby si vyžádá
schválení a rozhodnutí zapíše do auditu. Před odesláním volání zkontroluje
nastavení serveru, porovná aktuální definici nástroje s katalogem a ověří
argumenty. Při změně definice nebo po přechodu ze starší verze zvolte na stránce
**MCP servery** v nastavení tlačítko **Vyhledat nástroje**. Viz *MCP agenti*.

Při směrování má každé kolo modelu vlastní rezervaci tokenů. Další kolo dostane
výsledek nástroje jako data a odhad tokenů vychází z doplněného rozhovoru. Audit
u rozhodnutí a výsledků nástrojů uvádí použitý model a připojení k poskytovateli.

Tlačítko *Zastavit* ponechá dosud přijatý text a zablokuje přijímání dalších
volání k odeslání. Dříve přijaté volání může ještě doběhnout a provést změny.

## Známá omezení

- Odpovědi se vykreslují jako Markdown — nadpisy, seznamy, tabulky, citace,
  řádkový kód i bloky kódu, a bloky kódu mají **zvýrazněnou syntaxi** pro Rust,
  C#, C/C++, Go, JavaScript/TypeScript, Python, SQL, TOML, JSON, Markdown,
  HTML/XML, CSS, PowerShell a Windows batch i POSIX shelly. Odkazy v odpovědi se
  kreslí jako text, nikoli otevírají.
- Transkript je jen v paměti. Zavřením RCommanderu rozhovor skončí; místní
  úložiště je v plánu.
- Nedokončená odpověď se vykresluje průběžně, takže Markdown tabulka nebo blok
  kódu může chvíli vypadat divně a srovná se, až dorazí zbytek řádku.
