# Starts a program on foxhound with the settings tested on a 12 GB RTX card (Series X profile,
# 2560x1440 output, DLSS Quality when NVIDIA Streamline is set up).
#
#   .\scripts\play-foxhound.ps1 -Exe 'D:\Games\MyCopy'
#   .\scripts\play-foxhound.ps1 -Exe ... -Dlss off            the program's own upscaling, no DLSS
#   .\scripts\play-foxhound.ps1 -Exe ... -Dlss balanced -FrameGen
#   .\scripts\play-foxhound.ps1 -Exe ... -SeriesS             Series S profile (1280x720 inside, faster, softer)
#   .\scripts\play-foxhound.ps1 -Exe ... -Build diag          diagnostics build (slower; captures, timelines)
#   .\scripts\play-foxhound.ps1 -Exe ... -More @{VICTORY_AMBIENT_SPECULAR='0'}   add or override switches
#   .\scripts\play-foxhound.ps1 -Exe ... -PrepareOnly         translate shaders and compile pipelines, do not start
#   .\scripts\play-foxhound.ps1 -Exe ... -NoPrepare           start at once (the run compiles what is missing: stutter)
#
# Before the program starts, the launcher translates the program's shaders (a few minutes, once per build of foxhound
# and per set of switches) and compiles every pipeline earlier runs asked for (minutes after a new build or driver,
# seconds otherwise). Both use the very switches of the run: translations made with other switches are not found
# by the run, which then translates and compiles while you play.
#
# Build first (README). Run from a normal window, not as administrator. Each run writes a log to
# %LOCALAPPDATA%\victory\logs. Every VICTORY_... switch is described in a comment where the code reads it.
param(
    [Parameter(Mandatory)][string]$Exe,
    [ValidateSet('diag', 'release')][string]$Build = 'release',
    [switch]$SeriesS,
    # 1440: output and scene 2560x1440 (Series X, the image is patched); 3440: output and scene 3440x1440
    # ultrawide (Series X, the image is patched); 1080to1440: scene 1920x1080 upscaled by the program;
    # 4k: the stock Series X output (3840x2160).
    # (0.8.3's 1200 is gone: no profile patches the output to 1920x1200.)
    [ValidateSet('1440', '3440', '1080to1440', '4k')][string]$Res = '1440',
    # DLSS Super Resolution in place of the program's upscaling; needs NVIDIA Streamline (README).
    [ValidateSet('off', 'dlaa', 'quality', 'balanced', 'performance', 'ultraperformance')][string]$Dlss = 'balanced',
    # DLSS Frame Generation (RTX 40 or later, hardware-accelerated GPU scheduling on); needs DLSS.
    [switch]$FrameGen,
    # Frames begin every 1/Fps s whatever the program asks (it asks 1/30); the frame time is the layer's limit.
    [ValidateRange(1, 1000)][int]$Fps = 0,
    [switch]$PrepareOnly,
    [switch]$NoPrepare,
    [hashtable]$More = @{}
)
$repo = Split-Path $PSScriptRoot -Parent
$settings = @{
    # Submission and copy machinery
    VICTORY_THIN = '1'; VICTORY_JOIN_PARTS = '8'; VICTORY_RELAY = '2'; VICTORY_RELAY_COPY = '1'; VICTORY_WIDE_BACK = '1'
    VICTORY_CARD_REHASH_RUNS = '1'; VICTORY_JOIN_COPIES = '1'; VICTORY_CARD_STEPS = '2'; VICTORY_CARD_AWAKE = '1'
    VICTORY_CARD_BUFFERS_MIN_KB = '64'; VICTORY_INDIRECT_WINDOW = '1'; VICTORY_INDIRECT_BATCH = '2'
    VICTORY_UPLOAD_AHEAD = '1'; VICTORY_SHOW_AFTER = '1'; VICTORY_MAP_THREADS = '1'
    # Shader writes into big write-combined copies stay on the card (-5 ms a frame)
    VICTORY_WC_NO_BACK = '1'; VICTORY_WC_NO_BACK_MIN_KB = '1024'
    # The program's page-mapping copies kept without Windows views (no heavy scene freezes at scene cuts)
    VICTORY_SOFT_VIEWS = 'copies'
    # Textures: pool with no blocks made ahead, no catch-up, levels not on demand (sharp); passes of 16 ms, the
    # layer's own default again (0.8.3 set 24 here and in the launcher without an A/B)
    VICTORY_TEXTURE_POOL = '1'; VICTORY_RIPE_BLOCKS = '0'; VICTORY_TEXTURE_NO_WAIT = '1'; VICTORY_TEXTURE_CATCHUP = '0'
    VICTORY_LEVELS_ON_DEMAND = '0'
    VICTORY_PRELUDE_UPLOADS = '1'; VICTORY_SHOW_NEW_LATER = '1'; VICTORY_POOL_SMALL = '0'; VICTORY_TABLED_REREAD = '1'
    VICTORY_QUEUE_HOST_TEXTURES = '0'
    # A frame's texture passes within 8 ms together; helpers woken at each submission's start (PR #13)
    VICTORY_TEXSPK_PASS_MS = '8'; VICTORY_PASSES_HOT = '1'
    VICTORY_SUBMIT_SPLIT = '1'; VICTORY_ASK_FIRST = '1'; VICTORY_OFF_LINE = '1'
    # Write faults without the guards' lock (issue #8): the program's threads waited 13-17 ms a frame; 2-3 % faster
    VICTORY_FAULT_UNLOCKED = '1'
    # Stores into guarded memory done beside the guard; blocks written again and again left open for 50 ms
    # (2026-11-28: waits for the guards 8.7 -> 2.5 ms a frame, changes of protection 14.3 -> 8.7 ms)
    VICTORY_STORE_BESIDE = '1'; VICTORY_GUARD_HOT = '50'
    # Descriptor heaps' records
    VICTORY_HEAP_SYNC_FIRST = '1'; VICTORY_SYNC_IN_PLACE = '1'; VICTORY_SPANS_QUICK = '1'; VICTORY_SYNC_FINE = '1'
    VICTORY_HEAP_SYNC_AT_SUBMIT = '1'
    # The layer's own threads that a frame waits for run above normal priority (one run each: heavy scene frame time
    # mean 37.2 -> 36.6 ms, worst second 74.8 -> 63.8, median unchanged)
    VICTORY_HELPER_PRIORITY = '1'
    # Light without the program's ray tracing: an estimate of indirect light and of reflections
    VICTORY_AMBIENT = '0.8'; VICTORY_AMBIENT_AIR = '1.5'; VICTORY_AMBIENT_SPECULAR = '1'
    # Pixel programs keep the console's early depth test
    VICTORY_EARLY_DEPTH = '1'
    # Pipelines the program makes are written down, so `victory warm` can make them ahead
    VICTORY_PIPELINE_BOOK = '1'
    # (KEEP_SHOWN, QUEUE_SNAPSHOT and PRESSURE_RELATIVE are no longer set here: the layer's defaults decide, as for
    # the launcher. 0.8.3 set KEEP_SHOWN=2, QUEUE_SNAPSHOT=1 and, above 16 GB of RAM, PRESSURE_RELATIVE=1 together
    # with 24 ms texture passes; the gain was measured for the four together, never one by one.)
}
if (-not $SeriesS) {
    if ($Res -eq '1440') { $settings.VICTORY_NATIVE_1440P = '1' }
    elseif ($Res -eq '3440') { $settings.VICTORY_NATIVE_ULTRAWIDE = '1' }
    elseif ($Res -eq '1080to1440') { $settings.VICTORY_RENDER_1080P = '1' }
}
if ($Dlss -ne 'off') {
    # The folder in the window, and nothing else. With none, or none holding sl.interposer.dll, stop: a run
    # that goes on without DLSS loses frame generation and the upscaling asked for, and the mistake shows up
    # as a wrong picture rather than as a missing SDK.
    $sl = $env:VICTORY_STREAMLINE_DIR
    if (-not $sl) {
        Write-Host "VICTORY_STREAMLINE_DIR is not set, so no sl.interposer.dll was found (checked no path): stopping, since DLSS was asked for. Set VICTORY_STREAMLINE_DIR to the Streamline folder or pass -Dlss off to run without it."
        exit 2
    }
    $slDll = Join-Path $sl 'sl.interposer.dll'
    if (-not (Test-Path $slDll)) {
        Write-Host "No NVIDIA Streamline in ${sl}: $slDll is missing (set VICTORY_STREAMLINE_DIR, see README): stopping, since DLSS was asked for. Pass -Dlss off to run without it."
        exit 2
    }
    $settings.VICTORY_DLSS = '1'; $settings.VICTORY_DLSS_MODE = $Dlss; $settings.VICTORY_STREAMLINE_DIR = $sl
    if ($FrameGen) { $settings.VICTORY_FRAMEGEN = '1' }
}
if ($Fps -gt 0) { $settings.VICTORY_FRAME_INTERVAL_US = [string][int][math]::Round(1000000 / $Fps) }
foreach ($k in $More.Keys) { $settings[$k] = $More[$k] }
$console = if ($SeriesS) { 'series-s' } else { 'series-x' }

$victory = Join-Path $repo "target\$Build\victory.exe"
if (-not (Test-Path $victory)) { Write-Host "No $victory. Build it first (README)."; return }
if (-not (Test-Path -LiteralPath $Exe)) { Write-Host "No $Exe."; return }
# A folder in place of the executable: the one .exe in it (of several, the one whose name begins with 'game').
if (Test-Path -LiteralPath $Exe -PathType Container) {
    $found = @(Get-ChildItem -LiteralPath $Exe -Filter *.exe -File)
    if ($found.Count -gt 1) { $found = @($found | Where-Object Name -like 'game*') }
    if ($found.Count -ne 1) { Write-Host "$Exe is a folder without one clear executable: give the program's .exe."; return }
    $Exe = $found[0].FullName
}
# Two runs of this build at once (a prepare while playing, or two prepares) would want the same cache and
# the same pipeline book; the machine wrapper has the same guard. Only this build's executable counts.
$running = @(Get-Process -Name 'victory' -ErrorAction SilentlyContinue | Where-Object {
        try { $_.Path -and ([IO.Path]::GetFullPath($_.Path) -eq $victory) } catch { $false }
    })
if ($running.Count -gt 0) {
    Write-Host ("Already running: {0} (pid {1}). Close it first." -f $victory, (($running | ForEach-Object Id) -join ', '))
    exit 2
}
# Switches left over in this window are cleared; path settings and the switches victory.toml cannot give stay
# (the eight after the paths are read by the engine, by the tools, or by the title profile's status, and are
# named in AGENTS.md 2.2 and the comments where the code reads them).
$paths = 'VICTORY_CONFIG', 'VICTORY_GAME_DIR', 'VICTORY_CACHE_DIR', 'VICTORY_DATA_DIR', 'VICTORY_STREAMLINE_DIR',
    'VICTORY_TITLE_PROFILE', 'VICTORY_TITLE_PROFILE_DIR', 'VICTORY_PROFILE_ANY_EXE', 'VICTORY_BCPACK_TABLES',
    'VICTORY_LOG', 'VICTORY_PIPELINE_LIST', 'VICTORY_WARM_PROCESSES', 'VICTORY_FACE_SHAPES_FIRST_USE'
Get-ChildItem Env:VICTORY_* -ErrorAction SilentlyContinue | Where-Object { $_.Name -notin $paths } | ForEach-Object { Remove-Item "Env:$($_.Name)" }
foreach ($k in $settings.Keys) { Set-Item "Env:$k" $settings[$k] }

$logs = Join-Path $env:LOCALAPPDATA 'victory\logs'; New-Item -ItemType Directory -Force $logs | Out-Null
if (-not $NoPrepare) {
    # The tools cannot ask the card as a run does: NVIDIA and Intel cards run waves of 32 lanes, AMD cards the
    # console's 64 (no setting). With several cards the run uses the fast one, which an NVIDIA card is taken to be.
    $cards = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue | ForEach-Object Name)
    if ($cards -match 'NVIDIA' -or -not ($cards -match 'AMD|Radeon')) { $env:VICTORY_HOST_WAVE = '32' }
    Push-Location $repo
    try {
        # Shaders: once per build and per set of switches (some change a translation; what is translated
        # already is found again, so a needless pass costs half a minute).
        $exeInfo = Get-Item $victory
        # The title profile decides translations too, so the stamp carries a hash of the installed
        # profile.toml: editing that file must translate again, and its status summary (which a comment does
        # not change) would not notice. The file is the one the status line names in its `file=` field, found
        # the way the launcher finds it (apps\victory\src\title_profile.rs, `status_line`). A file the status
        # names but that cannot be read gets a word of its own, `unreadable`, not the empty field an
        # unfinished Get-FileHash left behind (its failure is not terminating, so -ErrorAction Stop is what
        # makes the catch see it). A profile the status refuses outright is `none`: such a run translates
        # without a profile, so its key is the same as a run with none.
        $profileLine = @(& $victory title-profile status $Exe 2>$null | Where-Object { "$_" -like 'PROFILE *' }) -join ' '
        # A profile path holding two consecutive spaces cannot survive the status line: `field()`
        # (apps\victory\src\title_profile.rs:241) joins every run of whitespace into one space, so the
        # path read here does not exist and the run is stamped `none` -- as if there were no profile at
        # all; an edit to that profile would then not stamp a translation. Accepted: no installed profile
        # has such a path, and the mistake would point at the folder's name, not at this script.
        $profileFile = if ($profileLine -match '(?:^|\s)file=(.+?)(?:\s*\||$)') { $Matches[1].Trim() } else { '' }
        $profileHash = if ($profileFile -and (Test-Path -LiteralPath $profileFile)) {
            try { (Get-FileHash -LiteralPath $profileFile -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant() }
            catch { 'unreadable' }
        } else { 'none' }
        # The folders decide which translations are found, and they come from the environment or from the
        # config file's [paths]. `config` prints what the run itself resolves (apps\victory\src\main.rs,
        # `show_config`), so a run without VICTORY_CACHE_DIR / VICTORY_DATA_DIR -- the documented direct
        # invocation -- does not stamp two empty fields and skip the prepare for a different [paths].
        # A field `config` does not give falls back to the environment only when that value is there;
        # with neither, stop: a placeholder would stamp two different [paths] alike, and the prepare
        # would then be skipped for a cache that holds other translations.
        $cacheDir = $null
        $dataDir = $null
        foreach ($line in @(& $victory config 2>$null)) {
            $l = "$line"
            if ($l -match '^cache_dir\s*:\s*(.*)$') { $cacheDir = $Matches[1].Trim() }
            elseif ($l -match '^data_dir\s*:\s*(.*)$') { $dataDir = $Matches[1].Trim() }
        }
        $configExit = $LASTEXITCODE
        if (-not $cacheDir) { $cacheDir = $env:VICTORY_CACHE_DIR }
        if (-not $dataDir) { $dataDir = $env:VICTORY_DATA_DIR }
        if (-not $cacheDir -or -not $dataDir) {
            $missing = @()
            if (-not $cacheDir) { $missing += 'cache_dir' }
            if (-not $dataDir) { $missing += 'data_dir' }
            Write-Host ("'victory config' gave no {0} (exit {1}): the cache and data folders decide which translations are found, so this run cannot be stamped. Set VICTORY_CACHE_DIR / VICTORY_DATA_DIR or fix the config file." -f ($missing -join ' and no '), $configExit)
            exit 2
        }
        # Only the switches that change a translation: the shader cache's key, which
        # crates\victory-gpu\src\shader_cache.rs builds (`build`, lines 62-186) from a list kept by hand
        # there (lines 83-134, including VICTORY_LDS_UNBOUNDED at line 111, read at lines 313-316 and
        # applied by `with_lds_unbounded` at line 228; crates\victory-shader\src\emit\lower.rs line 770)
        # plus `victory_shader::emit::switch_names()` at line 145, which crates\victory-shader\build.rs
        # fills by scanning that crate's src for "VICTORY_..." literals (lines 51-64). The list below is
        # that union, sorted, 65 names; the scan also finds the two build-time names the build itself sets,
        # VICTORY_SHADER_SOURCE_HASH and VICTORY_SHADER_SWITCHES. A launcher switch outside this list
        # cannot change a translation. The launcher's own launcher\Launcher.cs keeps a different list,
        # NotOfShaders (line 831): what a launched run does not hand to the shaders at all (DLSS, frame
        # rate, log level, ...), not the complement of this one (it omits several names here and names
        # several that are not switches).
        $ofShaders = @(
            'VICTORY_ADAPTER', 'VICTORY_AMD_DIMS_APART', 'VICTORY_AMD_FOLD_BITS', 'VICTORY_ATOMIC_SUB_LOOP',
            'VICTORY_BVH_BOUNDS', 'VICTORY_BVH_BUILDER', 'VICTORY_BVH_FENCES', 'VICTORY_CONSOLE_DXC',
            'VICTORY_CUT_LANE_COUNT', 'VICTORY_D3D12_DEBUG', 'VICTORY_DESC_WHY', 'VICTORY_DIFF_ONLY',
            'VICTORY_DXIL', 'VICTORY_EARLY_DEPTH', 'VICTORY_EMIT_DUMP', 'VICTORY_F16_NEAREST',
            'VICTORY_FAULT_NOTES_WAVE', 'VICTORY_FILTER_3D', 'VICTORY_FIRST_HALF', 'VICTORY_FIRSTLANE_OWN',
            'VICTORY_GROUP_SYNC', 'VICTORY_HEAP_VIEW_ADDRESSES', 'VICTORY_HELPER_OWN', 'VICTORY_HOST_FLOAT',
            'VICTORY_HW_RT', 'VICTORY_HW_RT_CENSUS', 'VICTORY_HW_RT_LIFT', 'VICTORY_INT_NATIVE',
            'VICTORY_LDS_BOUNDS', 'VICTORY_LDS_FIRST_INIT', 'VICTORY_LDS_LOOP_ATOMICS', 'VICTORY_LDS_UNBOUNDED',
            'VICTORY_LOOP_TRIPS', 'VICTORY_LOOPS_WAVE', 'VICTORY_MEET_LOWERING', 'VICTORY_MEMORY_NEAR',
            'VICTORY_MESH_OUTPUT_STRICT', 'VICTORY_NAN_GUARD', 'VICTORY_NULL_VIEW', 'VICTORY_PC_DXC',
            'VICTORY_PROBE', 'VICTORY_RDNA_FLOAT', 'VICTORY_REF_PS', 'VICTORY_REF_VS', 'VICTORY_SHADER_CENSUS',
            'VICTORY_SHADER_LOOP_LIMIT', 'VICTORY_SHADER_OPT', 'VICTORY_SHADER_SOURCE_HASH', 'VICTORY_SHADER_SWITCHES',
            'VICTORY_SHADOW_RAYS_LIT', 'VICTORY_STALL_LANES', 'VICTORY_STRICT_JOINS', 'VICTORY_TYPED_STORE_BASE',
            'VICTORY_USER_NODE', 'VICTORY_WARP', 'VICTORY_WATER_ALL_WRITE', 'VICTORY_WATER_LOCAL_PLAIN',
            'VICTORY_WATER_TILE_APPEND', 'VICTORY_WAVE_DEEP_SKIPS', 'VICTORY_WAVE_LOCAL', 'VICTORY_WAVE_OWN_BITS',
            'VICTORY_WAVE_WHY', 'VICTORY_WAVE_WIDE', 'VICTORY_WAVE_WIDE_GENERIC', 'VICTORY_WAVE_WIDE_REFUSED'
        )
        $translated = $settings.GetEnumerator() | Where-Object { $ofShaders -contains $_.Name } | Sort-Object Name |
            ForEach-Object { "$($_.Name)=$($_.Value)" }
        # What a translation depends on: this build's executable, the host wave, the installed profile's
        # contents, the cache and data folders (translations live in the cache), and those switches alone. A
        # switch that only changes the run (frame generation, DLSS mode, the frame rate, the pipeline book,
        # the log level) leaves the stamp alone and costs no translation.
        $stamp = (@(
            "exe=$($exeInfo.Length) $($exeInfo.LastWriteTimeUtc.Ticks)"
            "wave=$env:VICTORY_HOST_WAVE"
            "profile=$profileHash"
            "cache=$cacheDir"
            "data=$dataDir"
        ) + @($translated)) -join "`n"
        $stampFile = Join-Path $env:LOCALAPPDATA "victory\prepared-$Build.txt"
        if ((Get-Content $stampFile -Raw -Encoding UTF8 -ErrorAction SilentlyContinue) -ne $stamp) {
            Write-Host 'Translating the program''s shaders (once per build: a few minutes, up to 15 on a first install; it uses the processor, not the card)...'
            & $victory shaders (Split-Path -Parent $Exe) 2>&1 | ForEach-Object { $l = "$_"; if ($l -match '^\d+ shaders in the cache') { Write-Host "  $l" } elseif ($l -notmatch '^\d{4}-\d\d-\d\dT') { $l } } | Select-Object -Last 3
            if ($LASTEXITCODE -eq 0) {
                # Beside the stamp first, then moved over it: a prepare killed mid-write leaves the old stamp
                # whole instead of a half one that would translate on the next run. Flushed to the disk
                # before the rename, so that a power cut cannot leave a renamed, half-written stamp.
                $stampNew = "$stampFile.new"
                $stampBytes = [Text.UTF8Encoding]::new($false).GetBytes($stamp)
                $stream = [IO.File]::Open($stampNew, [IO.FileMode]::Create, [IO.FileAccess]::Write, [IO.FileShare]::None)
                try { $stream.Write($stampBytes, 0, $stampBytes.Length); $stream.Flush($true) } finally { $stream.Dispose() }
                Move-Item -LiteralPath $stampNew -Destination $stampFile -Force
            }
        }
        Write-Host 'Compiling the pipelines earlier runs asked for (seconds, or minutes after a new build or driver)...'
        & $victory warm 2>&1 | ForEach-Object { $l = "$_"; if ($l -match '^\d+ of \d+') { Write-Host "  $l" } elseif ($l -notmatch '^\d{4}-\d\d-\d\dT') { $l } } | Select-Object -Last 2
    } finally { Pop-Location; Remove-Item Env:VICTORY_HOST_WAVE -ErrorAction SilentlyContinue }
}
if ($PrepareOnly) { return }
$log = Join-Path $logs ('foxhound-{0:yyyyMMdd-HHmmss}.log' -f (Get-Date))
$writer = [IO.StreamWriter]::new($log, $false, [Text.UTF8Encoding]::new($false)); $writer.AutoFlush = $true
# The header carries the switches this script sets and every inherited setting it keeps (the `$paths`
# names), so that a VICTORY_LOG, VICTORY_FACE_SHAPES_FIRST_USE or VICTORY_TITLE_PROFILE from the window
# shows up in the log instead of changing the run invisibly. The inherited settings get a line of their
# own: a reader that splits the first line on "switches:" keeps seeing just the switches.
$switches = ($settings.GetEnumerator() | Sort-Object Name | ForEach-Object { "$($_.Name)=$($_.Value)" }) -join ' '
$inherited = @($paths | Where-Object { $null -ne [Environment]::GetEnvironmentVariable($_) } | ForEach-Object {
        "$_=$([Environment]::GetEnvironmentVariable($_))"
    }) -join ' '
$writer.WriteLine("# console=$console build=$Build switches: $switches")
if ($inherited) { $writer.WriteLine("# paths: $inherited") }
Write-Host "Log: $log"
Push-Location $repo   # victory.toml is read from here
try { & $victory run $Exe --console $console --execute 2>&1 | ForEach-Object { $line = "$_"; $writer.WriteLine($line); $line } }
finally { Pop-Location; $writer.Dispose() }
