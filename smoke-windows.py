"""Run on an interactive Windows desktop: py smoke-windows.py [release-exe].
Uses temporary app data and synthetic Codex, DSH, and Claude logs; does not touch real tasks or logs.
"""
from contextlib import closing
import ctypes as c
from ctypes import wintypes as w
import datetime as dt
import json
import os
from pathlib import Path
import sqlite3
import struct
import subprocess
import sys
import tempfile
import time

u = c.WinDLL('user32', use_last_error=True)
PTR = c.c_ssize_t
WINFUN = c.WINFUNCTYPE(w.BOOL, w.HWND, PTR)

def fn(name, ret, *args):
    f = getattr(u, name)
    f.argtypes = args
    f.restype = ret
    return f

post = fn('PostMessageW', w.BOOL, w.HWND, w.UINT, c.c_size_t, PTR)
send = fn('SendMessageW', PTR, w.HWND, w.UINT, c.c_size_t, PTR)
vis = fn('IsWindowVisible', w.BOOL, w.HWND)
get_style = fn('GetWindowLongPtrW', PTR, w.HWND, c.c_int)
get_class_long = fn('GetClassLongPtrW', c.c_size_t, w.HWND, c.c_int)
get_pid = fn('GetWindowThreadProcessId', w.DWORD, w.HWND, c.POINTER(w.DWORD))
get_class = fn('GetClassNameW', c.c_int, w.HWND, w.LPWSTR, c.c_int)
enum = fn('EnumWindows', w.BOOL, WINFUN, PTR)
dpi_for = fn('GetDpiForWindow', w.UINT, w.HWND)
get_rect = fn('GetWindowRect', w.BOOL, w.HWND, c.POINTER(w.RECT))
get_foreground = fn('GetForegroundWindow', w.HWND)
find_child = fn('FindWindowExW', w.HWND, w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR)
get_alpha = fn('GetLayeredWindowAttributes', w.BOOL, w.HWND, w.LPDWORD, c.POINTER(w.BYTE), w.LPDWORD)
get_control = fn('GetDlgItem', w.HWND, w.HWND, c.c_int)
fn('SetProcessDpiAwarenessContext', w.BOOL, PTR)(-4)


def wait(check, msg, time_limit=7):
    limit = time.monotonic() + time_limit
    while time.monotonic() < limit:
        val = check()
        if val:
            return val
        time.sleep(.045)
    raise AssertionError(msg)


def window(pid, kind):
    result = []
    @WINFUN
    def collect(hwnd, _):
        actual = w.DWORD()
        get_pid(hwnd, c.byref(actual))
        if actual.value == pid:
            buf = c.create_unicode_buffer(160)
            get_class(hwnd, buf, len(buf))
            if buf.value == kind:
                result.append(hwnd)
        return 1
    enum(collect, 0)
    return next(iter(result), 0)


def bounds(hwnd):
    rc = w.RECT()
    assert get_rect(hwnd, c.byref(rc))
    return rc


def dims(hwnd):
    rc = bounds(hwnd)
    return rc.right-rc.left, rc.bottom-rc.top


def append(f, kind, payload):
    with f.open('a', encoding='utf-8') as out:
        json.dump({'type': kind, 'timestamp': dt.datetime.now(dt.timezone.utc).isoformat(timespec='milliseconds').replace('+00:00', 'Z'), 'payload': payload}, out, ensure_ascii=False)
        out.write('\n')


def event(f, kind, turn):
    append(f, 'event_msg', {'type': kind, 'turn_id': turn})


def verify_icon(exe):
    kernel = c.WinDLL('kernel32', use_last_error=True)

    def kernel_fn(name, result, *args):
        f = getattr(kernel, name)
        f.argtypes = args
        f.restype = result
        return f

    load = kernel_fn('LoadLibraryExW', w.HMODULE, w.LPCWSTR, w.HANDLE, w.DWORD)
    free = kernel_fn('FreeLibrary', w.BOOL, w.HMODULE)
    find = kernel_fn('FindResourceW', w.HANDLE, w.HMODULE, c.c_void_p, c.c_void_p)
    size = kernel_fn('SizeofResource', w.DWORD, w.HMODULE, w.HANDLE)
    get = kernel_fn('LoadResource', w.HANDLE, w.HMODULE, w.HANDLE)
    ptr = kernel_fn('LockResource', c.c_void_p, w.HANDLE)
    module = load(str(exe), None, 2)  # LOAD_LIBRARY_AS_DATAFILE: no code is run.
    assert module, c.WinError(c.get_last_error())
    try:
        def read(name, kind):
            handle = find(module, name, kind)
            assert handle, f'missing resource {name} (kind {kind})'
            address = ptr(get(module, handle))
            assert address
            return c.string_at(address, size(module, handle))

        group = read(101, 14)  # RT_GROUP_ICON
        src = Path(__file__).with_name('todo-board.ico').read_bytes()
        count = struct.unpack_from('<H', group, 4)[0]
        assert group[:6] == src[:6] and count == 9
        sizes = set()
        for i in range(count):
            a, b = 6+i*14, 6+i*16
            assert group[a:a+2] == src[b:b+2]
            sizes.add(src[b] or 256)
            length, start = struct.unpack_from('<II', src, b+8)
            icon_id = struct.unpack_from('<H', group, a+12)[0]
            assert read(icon_id, 3) == src[start:start+length]  # RT_ICON
        assert sizes == {16, 20, 24, 32, 40, 48, 64, 128, 256}
    finally:
        free(module)
    print('Windows icon resource: all nine sizes match their source ICO.')


def run(exe):
    with tempfile.TemporaryDirectory(prefix='todo-board-smoke-') as temp:
        root = Path(temp)
        codex = root/'codex'
        runs = codex/'sessions'/'2026'/'12'/'08'
        runs.mkdir(parents=True)
        data = root/'board'
        f = runs/'rollout-fixture.jsonl'
        append(f, 'session_meta', {'id':'chat-1', 'source':'vscode', 'originator':'Codex Desktop'})
        event(f, 'task_started', 'history')
        event(f, 'task_complete', 'history')
        with (codex/'session_index.jsonl').open('w', encoding='utf-8') as index:
            index.write(json.dumps({'id':'chat-1', 'thread_name':'测试对话'}, ensure_ascii=False)+'\n')
        env = os.environ | {'CODEX_HOME': str(codex), 'DSH_HOME': str(root/'dsh'), 'CLAUDE_CONFIG_DIR': str(root/'claude'), 'TODO_BOARD_DATA_DIR': str(data)}
        state_file = data/'state.json'

        def state():
            try:
                return json.loads(state_file.read_text(encoding='utf-8'))
            except (FileNotFoundError, PermissionError, ValueError):
                return {}

        with subprocess.Popen([str(exe)], env=env) as child:
            board = None
            try:
                board = wait(lambda: window(child.pid, 'TodoBoard.NativeWindow'), 'main window missing')
                assert wait(lambda: vis(board), 'not visible on startup')
                assert get_style(board, -20)&0x80000 and get_style(board, -20)&8, 'not layered/topmost'
                assert get_class_long(board, -34) and get_class_long(board, -14), 'window class icons missing'
                d = lambda n: (n*dpi_for(board)+48)//96
                single_row = lambda: d(7)*2+d(31)
                wait(lambda: dims(board)[1] == single_row(), 'initial conversation row missing')
                def mouse(m, x, y, wp=0):
                    assert post(board, m, wp, (y&65535)<<16|(x&65535))
                def click(x, y):
                    mouse(0x0201, x, y, 1)
                    mouse(0x0202, x, y)
                click(dims(board)[0]-d(19), d(20))
                def editor():
                    host = wait(lambda: window(child.pid, 'TodoBoard.NewItem'), 'inline edit did not open')
                    edit = wait(lambda: find_child(host, None, 'Edit', None), 'input control missing')
                    alpha, flags = w.BYTE(), w.DWORD()
                    assert get_alpha(host, None, c.byref(alpha), c.byref(flags)) and alpha.value == 0 and flags.value & 2, 'input host is not fully transparent'
                    return host, edit

                def set_value(edit, text):
                    value = c.create_unicode_buffer(text)
                    assert send(edit, 0x000C, 0, c.addressof(value)), 'WM_SETTEXT rejected'
                    assert send(edit, 0x000E, 0, 0) == len(text), 'draft text did not reach the window'

                host, edit = editor()
                for ch in ' 工具链冒烟待办 ':
                    post(edit, 0x0102, ord(ch), 0)
                wait(lambda: send(edit, 0x000E, 0, 0) == len(' 工具链冒烟待办 '), 'typed characters missing')
                post(edit, 0x010D, 0, 0)  # WM_IME_STARTCOMPOSITION
                post(edit, 0x0100, 13, 0)
                time.sleep(.15)
                assert vis(host) and not state().get('todos'), 'Enter saved during IME composition'
                post(edit, 0x010E, 0, 0)  # WM_IME_ENDCOMPOSITION
                post(edit, 0x0100, 13, 0)
                wait(lambda: state().get('todos'), 'inline edit not saved')
                assert state()['todos'][0]['text']=='工具链冒烟待办'
                wait(lambda: dims(board)[1] == d(7)*2+d(31)*2+d(9), 'board did not expand for two sections')

                def drag_chat():
                    y = d(7)+d(31)+d(9)+d(15)
                    mouse(0x0201, d(80), y, 1)
                    mouse(0x0200, d(80), d(20), 1)
                    mouse(0x0202, d(80), d(20))
                drag_chat()
                wait(lambda: state()['todos'][0]['attached'], 'chat did not attach')
                assert state()['todos'][0]['attached'][0]['title']=='测试对话'
                wait(lambda: dims(board)[1] == d(7)*2+d(31)*2, 'attached chat duplicated in the free list')
                assert not state().get('acknowledged'), 'dragging unexpectedly acknowledged the chat'
                original = state()['todos'][0]['id']
                before = dims(board)
                click(d(82), d(20))
                host, edit = editor()
                assert send(edit, 0x000E, 0, 0) == len('工具链冒烟待办'), 'rename did not load original text'
                assert dims(board) == before, 'rename inserted an extra row'
                set_value(edit, ' 已修改的待办 ')
                post(edit, 0x0100, 13, 0)
                wait(lambda: state()['todos'][0]['text'] == '已修改的待办', 'rename did not save')
                # Persistence precedes destruction of the old native EDIT. Wait for both.
                wait(lambda: not window(child.pid, 'TodoBoard.NewItem'), 'saved editor did not close')
                assert state()['todos'][0]['id'] == original and len(state()['todos'][0]['attached']) == 1
                click(d(82), d(20))
                host, edit = editor()
                set_value(edit, '取消修改')
                post(edit, 0x0100, 27, 0)
                wait(lambda: not vis(host), 'Escape did not close editor')
                assert state()['todos'][0]['text'] == '已修改的待办'
                click(d(35),d(7)+d(31)+d(15))
                wait(lambda: not state()['todos'][0]['attached'], 'dot did not detach')
                wait(lambda: dims(board)[1] == d(7)*2+d(31)*2+d(9), 'detached chat not shown again')
                click(d(37), d(7)+d(31)+d(9)+d(15))
                wait(lambda: bool(state().get('acknowledged')), 'free chat icon click did not acknowledge')
                assert state()['todos'][0]['id'] == original
                drag_chat()
                wait(lambda: state()['todos'][0]['attached'], 'chat did not reattach')
                click(d(20), d(21))
                wait(lambda: state().get('archived'), 'trash did not archive')
                assert not state()['todos'] and len(state()['archived'][0]['todo']['attached'])==1
                wait(lambda: dims(board)[1] == single_row(), 'archived chat not returned to free list')
                todo = state()['archived'][0]['todo']['id']
                post(board, 0x8000+12, todo, 0)
                wait(lambda: state().get('todos'), 'restore did not reinsert original')
                assert not state()['todos'][0]['attached']
                old_w = dims(board)[0]
                post(board, 0x8000+13, 1, 0)
                wait(lambda: state().get('theme')=='Graphite' and dims(board)[0]<old_w, 'theme did not apply and persist')
                def resize(left, delta):
                    rc = bounds(board)
                    x = d(3) if left else rc.right - rc.left - d(3)
                    mouse(0x0201, x, d(20), 1)
                    mouse(0x0200, x+delta, d(20), 1)
                    desired = rc.right - rc.left + (-delta if left else delta)
                    wait(lambda: abs(dims(board)[0] - desired) <= 1, 'edge drag did not resize')
                    after = bounds(board)
                    assert (after.right == rc.right if left else after.left == rc.left), 'opposite edge moved'
                    mouse(0x0202, rc.left+x+delta-after.left, d(20))
                    return wait(lambda: state().get('width') and abs(d(state()['width'])-desired) <= 1, 'width was not saved')
                resize(False, d(-37))
                resize(True, d(-56))
                saved_width = state()['width']

                def select_context_item(item):
                    rc = bounds(board)
                    pos = ((rc.top+d(20))&65535)<<16 | ((rc.left+d(82))&65535)
                    assert post(board, 0x007B, board, pos)
                    wait(lambda: window(child.pid, '#32768'), 'context menu did not open')
                    for _ in range(item):
                        assert post(board, 0x0100, 40, 0)  # Down skips the separator.
                    assert post(board, 0x0100, 13, 0)

                # Choose Settings through the real context menu, then exercise both dropdown notifications.
                select_context_item(1)
                settings = wait(lambda: window(child.pid, 'TodoBoard.NativeDialog'), 'settings did not open')
                size = wait(lambda: get_control(settings, 106), 'font size dropdown missing')
                gap = wait(lambda: get_control(settings, 107), 'row spacing dropdown missing')
                wait(lambda: vis(settings), 'settings not shown after controls were initialized')
                assert send(size, 0x0147, 0, 0) == 2 and send(gap, 0x0147, 0, 0) == 7
                def choose(ctl, cmd, index):
                    assert send(ctl, 0x014E, index, 0) == index
                    send(settings, 0x0111, (1<<16)|cmd, ctl)
                choose(size, 106, 10)
                choose(gap, 107, 13)
                expected = {'font_size': 22, 'row_spacing': 13}
                wait(lambda: state().get('typography') == expected, 'typography did not save')
                new_height = d(7)*2+d(45)*2+d(9)
                wait(lambda: dims(board)[1] == new_height, 'typography did not change layout')
                post(settings, 0x0010, 0, 0)
                wait(lambda: not vis(settings), 'settings did not close')

                before = bounds(board)
                grip, y = dims(board)[0] - d(44), d(20)
                mouse(0x0201, grip, y, 1)
                mouse(0x0200, grip-d(30), y, 1)
                moved_x = before.left - d(30)
                wait(lambda: bounds(board).left == moved_x, 'dragging handle did not move board')
                mouse(0x0202, grip, y)
                wait(lambda: state().get('position') == [moved_x, before.top], 'dragged position did not save')
                assert vis(board), 'dragging handle hid board'
                mouse(0x0201, grip, y, 1)
                mouse(0x0200, grip+d(2), y, 1)
                mouse(0x0202, grip+d(2), y)
                wait(lambda: not vis(board), 'clicking handle did not hide board')
                post(board, 0x8000+2, 1, 0x0202)
                wait(lambda: vis(board), 'grip-hidden board did not return from tray')
                assert bounds(board).left == moved_x, 'clicking handle moved board'

                mouse(0x0208, d(55), d(20))
                wait(lambda: not vis(board), 'middle click did not hide')
                foreground = get_foreground()
                event(f, 'task_started', 'live')
                wait(lambda: vis(board), 'fresh start did not wake board')
                assert get_foreground()==foreground, 'automatic reveal took foreground'
                mouse(0x0208, d(55), d(20))
                wait(lambda: not vis(board), 'second hide failed')
                event(f, 'item_completed', 'live')
                time.sleep(1.1)
                assert not vis(board), 'a progress event woke board'
                event(f, 'task_complete', 'live')
                wait(lambda: vis(board), 'explicit completion did not wake board')
                mouse(0x0208, d(55), d(20))
                wait(lambda: not vis(board), 'third hide failed')
                post(board, 0x8000+2, 1, 0x0202)
                wait(lambda: vis(board), 'tray click handler did not reveal board')
                select_context_item(3)  # Exit is the third selectable item.
                assert child.wait(timeout=7) == 0, 'context exit did not close cleanly'
            finally:
                if board:
                    post(board, 0x0010, 0, 0)
                try:
                    child.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    child.terminate()
        with subprocess.Popen([str(exe)], env=env) as restarted:
            board = None
            try:
                board = wait(lambda: window(restarted.pid, 'TodoBoard.NativeWindow'), 'restart missing board')
                wait(lambda: dims(board)[0] == d(saved_width) and dims(board)[1] == new_height, 'restart lost width or typography')
                assert state()['todos'][0]['text'] == '已修改的待办'
            finally:
                if board:
                    post(board, 0x0010, 0, 0)
                try:
                    restarted.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    restarted.terminate()
    print('Win32 smoke: transparent add/rename, IME guard, resize on both edges, saved typography and restart, grip click/drag, context exit, attachment, archive, theme, wake and tray passed.')


def run_projection(exe):
    with tempfile.TemporaryDirectory(prefix='todo-board-sqlite-') as temp:
        root = Path(temp)
        with closing(sqlite3.connect(root/'state_5.sqlite')) as db:
            db.executescript('''
                CREATE TABLE threads (id TEXT, name TEXT, title TEXT, recency_at_ms INTEGER,
                    updated_at_ms INTEGER, updated_at INTEGER, archived INTEGER,
                    originator TEXT, source TEXT, thread_source TEXT);
                INSERT INTO threads VALUES ('a', '只有 SQLite 的对话', '', 0, 0, 0, 0,
                    'Codex Desktop', 'vscode', 'user');
                INSERT INTO threads VALUES ('b', '不应显示的子代理', '', 0, 0, 0, 0,
                    'Codex Desktop', 'vscode', 'subagent');
                INSERT INTO threads VALUES ('c', '不应显示的 CLI', '', 0, 0, 0, 0,
                    'codex_cli_rs', 'cli', 'user');
            ''')
        h = sqlite3.connect(root/'thread_history_1.sqlite')
        try:
            h.executescript('''
                PRAGMA journal_mode=WAL;
                CREATE TABLE thread_history_projection_state (thread_id TEXT, next_rollout_ordinal INTEGER);
                CREATE TABLE thread_turns (thread_id TEXT, turn_id TEXT, status TEXT, started_at INTEGER,
                    completed_at INTEGER, rollout_ordinal INTEGER);
                CREATE INDEX by_ordinal ON thread_turns (thread_id, rollout_ordinal);
                INSERT INTO thread_history_projection_state VALUES ('a', 10);
            ''')
            h.execute("INSERT INTO thread_turns VALUES ('a', 'old', 'inProgress', ?, NULL, 1)", (int(time.time())-3600,))
            h.commit()
            env = os.environ | {'CODEX_HOME': str(root), 'DSH_HOME': str(root/'dsh'), 'CLAUDE_CONFIG_DIR': str(root/'claude'), 'TODO_BOARD_DATA_DIR': str(root/'board')}
            with subprocess.Popen([str(exe)], env=env) as child:
                board = None
                try:
                    board = wait(lambda: window(child.pid, 'TodoBoard.NativeWindow'), 'SQLite: no window')
                    d = lambda n: (n*dpi_for(board)+48)//96
                    wait(lambda: vis(board) and dims(board)[1] == d(7)*2+d(31), 'SQLite: did not show just the Desktop thread')
                    def hide():
                        post(board, 0x0208, 0, (d(20)<<16)|d(55))
                        wait(lambda: not vis(board), 'SQLite: hide failed')
                    hide()
                    h.execute("UPDATE thread_history_projection_state SET next_rollout_ordinal = 11")
                    h.commit()
                    time.sleep(1.1)
                    assert not vis(board), 'SQLite: warm progress replay woke board'
                    h.execute("INSERT INTO thread_turns VALUES ('a', 'new', 'inProgress', ?, NULL, 12)", (int(time.time()),))
                    h.execute("UPDATE thread_history_projection_state SET next_rollout_ordinal = 13")
                    h.commit()
                    wait(lambda: vis(board), 'SQLite: start did not wake board')
                    hide()
                    h.execute("UPDATE thread_turns SET status = 'completed', completed_at = ? WHERE turn_id = 'new'", (int(time.time()),))
                    h.commit()
                    wait(lambda: vis(board), 'SQLite: completion did not wake board')
                    hide()
                    h.execute("UPDATE thread_history_projection_state SET next_rollout_ordinal = 14")
                    h.commit()
                    time.sleep(1.1)
                    assert not vis(board), 'SQLite: repeated completion woke board'
                finally:
                    if board:
                        post(board, 0x0010, 0, 0)
                    try:
                        child.wait(timeout=2)
                    except subprocess.TimeoutExpired:
                        child.terminate()
        finally:
            h.close()
    print('SQLite-only smoke: Desktop filter, WAL updates, start/completion wake and replay suppression passed.')


def run_dsh(exe):
    with tempfile.TemporaryDirectory(prefix='todo-board-dsh-') as temp:
        root = Path(temp)
        codex, dsh, data = root/'codex', root/'dsh', root/'board'
        rollout = codex/'sessions'/'2026'/'12'/'09'/'rollout-fixture.jsonl'
        rollout.parent.mkdir(parents=True)
        append(rollout, 'session_meta', {'id': 'shared', 'source': 'vscode', 'originator': 'Codex Desktop'})
        event(rollout, 'task_started', 'old')
        event(rollout, 'task_complete', 'old')
        data.mkdir()
        state_file = data/'state.json'
        # A pre-upgrade state: still attached to the original Codex ID even though a DSH ID matches.
        state_file.write_text(json.dumps({'todos': [{'id': 1, 'text': '双源待办', 'attached': [
            {'id': 'shared', 'title': 'Codex 对话', 'status': 'Finished', 'activity': 0},
        ]}]}), encoding='utf-8')
        started = int(time.time()*1000)-2000
        workspace = dsh/'sessions'/'fixture-ws'

        def header(id, depth):
            return {'type': 'session', 'version': 4, 'id': id, 'createdAt': started,
                    'isSeeded': False, 'delegationDepth': depth}

        def frame(path, record):
            # A standard single-segment Zstd frame with one raw block; Rust tests also cover
            # compressed blocks and checksums. No extra Python package is needed here.
            body = (json.dumps(record, ensure_ascii=False, separators=(',', ':'))+'\n').encode()
            assert len(body) < 256
            with path.open('ab') as out:
                out.write(b'\x28\xb5\x2f\xfd\x20' + bytes([len(body)])
                          + (len(body)*8+1).to_bytes(3, 'little') + body)

        def setup(id, depth):
            path = workspace/('session-'+id)/'session.v4.jsonl.zstd'
            path.parent.mkdir(parents=True)
            frame(path, header(id, depth))
            return path

        log = setup('shared', 0)
        sub = setup('sub', 1)
        frame(sub, {'type': 'turn/start', 'seq': 1, 'time': started, 'data': {'turn': 1}})
        seq = 0

        def emit(kind, fields, now=None):
            nonlocal seq
            seq += 1
            frame(log, {'type': kind, 'seq': seq, 'time': int(time.time()*1000) if now is None else now, 'data': fields})

        emit('session/title', {'title': 'DSH 对话'}, started)
        emit('turn/start', {'turn': 1}, started)
        claude = root/'claude'
        project = claude/'projects'/'fixture'
        project.mkdir(parents=True)
        sid = '8aaa2b3c-1234-4444-9999-345678a0bbbb'
        cli = '8aaa2b3c-1234-4444-9999-345678a0cccc'
        claude_id = 'claude:'+sid
        def claude_emit(kind, *, owner=sid, file=sid, offset=0, **fields):
            at = dt.datetime.now(dt.timezone.utc) + dt.timedelta(seconds=offset)
            record = {'type': kind, 'sessionId': owner, 'timestamp': at.isoformat(), **fields}
            with (project/(file+'.jsonl')).open('a', encoding='utf-8') as out:
                out.write(json.dumps(record, ensure_ascii=False)+'\n')

        def claude_prompt(number, *, owner=sid, file=sid, entrypoint='claude-desktop-3p', offset=0):
            claude_emit('user', owner=owner, file=file, offset=offset, entrypoint=entrypoint,
                        promptId=f'prompt-{number}', uuid=f'start-{number}', message={'role': 'user', 'content': 'fixture'})

        claude_prompt(1, offset=-4)
        claude_emit('custom-title', customTitle='Claude 对话', offset=-4)
        claude_emit('system', subtype='stop_hook_summary', preventedContinuation=False, uuid='end-1', offset=-3)
        claude_prompt(99, owner=cli, file=cli, entrypoint='cli', offset=-1)
        claude_emit('custom-title', owner=cli, customTitle='不该覆盖标题')
        env = os.environ | {'CODEX_HOME': str(codex), 'DSH_HOME': str(dsh), 'CLAUDE_CONFIG_DIR': str(claude), 'TODO_BOARD_DATA_DIR': str(data)}
        with subprocess.Popen([str(exe)], env=env) as child:
            board = None
            try:
                board = wait(lambda: window(child.pid, 'TodoBoard.NativeWindow'), 'DSH: no window')
                d = lambda n: (n*dpi_for(board)+48)//96
                height = d(7)*2+d(31)*3
                wait(lambda: vis(board) and dims(board)[1] == height+d(9)+d(31), 'Mixed sources: list or CLI/subagent filter failed')

                def mouse(msg, x, y, keys=0):
                    assert post(board, msg, keys, (y<<16)|x)

                def state():
                    return json.loads(state_file.read_text(encoding='utf-8'))

                def attached():
                    return {row['id']: row for row in state()['todos'][0]['attached']}

                def acknowledge(row, x=100):
                    y = d(7)+d(31)*row+d(15)
                    mouse(0x0201, d(x), y, 1)
                    mouse(0x0202, d(x), y)

                y = d(7)+d(31)*2+d(9)+d(15)
                mouse(0x0201, d(80), y, 1)
                mouse(0x0200, d(80), d(20), 1)
                mouse(0x0202, d(80), d(20))
                wait(lambda: 'dsh:shared' in attached(), 'DSH: attachment not persisted')
                assert set(attached()) == {'shared', 'dsh:shared'}
                assert attached()['dsh:shared']['status'] == 'Unknown'
                wait(lambda: dims(board)[1] == height+d(9)+d(31), 'DSH: attached row duplicated in free list')
                y = d(7)+d(31)*3+d(9)+d(15)
                mouse(0x0201, d(80), y, 1)
                mouse(0x0200, d(80), d(20), 1)
                mouse(0x0202, d(80), d(20))
                wait(lambda: claude_id in attached(), 'Claude: attachment not persisted')
                assert set(attached()) == {'shared', 'dsh:shared', claude_id}
                assert attached()[claude_id]['title'] == 'Claude 对话' and attached()[claude_id]['status'] == 'Finished'
                wait(lambda: dims(board)[1] == height+d(31), 'Claude: attached row duplicated in free list')

                def hide():
                    mouse(0x0208, d(55), d(20))
                    wait(lambda: not vis(board), 'DSH: hide failed')

                acknowledge(2)
                acknowledge(3, x=52)  # Attached source icon is separate from the detach dot.
                wait(lambda: set(state().get('acknowledged', {})) == {'dsh:shared', claude_id},
                     'attached title and source icon did not acknowledge')
                assert set(attached()) == {'shared', 'dsh:shared', claude_id}
                hide()
                emit('step/start', {'turn': 1, 'step': 1})
                emit('session/title', {'title': 'DSH 有进展'})
                wait(lambda: attached()['dsh:shared']['title'] == 'DSH 有进展', 'DSH: title update not saved')
                assert not vis(board) and attached()['dsh:shared']['status'] == 'Running', 'DSH: progress status or wake incorrect'
                assert 'dsh:shared' in state()['acknowledged'], 'DSH: progress/rename cleared acknowledgement'
                emit('approval/asked', {'id': 'fixture-approval'})
                emit('session/title', {'title': 'DSH 等待确认'})
                wait(lambda: attached()['dsh:shared']['title'] == 'DSH 等待确认', 'DSH: approval not observed')
                assert not vis(board) and attached()['dsh:shared']['status'] == 'Unknown'
                foreground = get_foreground()
                emit('turn/end', {'turn': 1, 'reason': {'kind': 'completed'}})
                emit('session/title', {'title': 'DSH 已结束'})
                wait(lambda: vis(board) and attached()['dsh:shared']['title'] == 'DSH 已结束', 'DSH: completion did not wake board')
                assert get_foreground() == foreground and attached()['dsh:shared']['status'] == 'Finished'
                assert set(state()['acknowledged']) == {claude_id}, 'DSH: completion did not clear only its acknowledgement'
                hide()
                emit('turn/start', {'turn': 2})
                wait(lambda: vis(board), 'DSH: new turn did not wake board')
                assert get_foreground() == foreground
                hide()
                claude_prompt(2)
                wait(lambda: vis(board), 'Claude: new prompt did not wake board')
                assert get_foreground() == foreground
                hide()
                claude_emit('assistant', uuid='progress-2', message={'role': 'assistant', 'stop_reason': 'tool_use',
                                                                   'content': [{'type': 'tool_use'}]})
                claude_emit('custom-title', customTitle='Claude 改名')
                wait(lambda: attached()[claude_id]['title'] == 'Claude 改名', 'Claude: title update not saved')
                assert not vis(board) and attached()[claude_id]['status'] == 'Running'
                assert not state().get('acknowledged'), 'Claude: new prompt did not clear acknowledgement'
                claude_emit('system', subtype='stop_hook_summary', preventedContinuation=False, uuid='end-2')
                wait(lambda: vis(board), 'Claude: completion did not wake board')
                assert get_foreground() == foreground
                # The board persists updated titles, but does not rewrite state for status alone.
                claude_emit('custom-title', customTitle='Claude 已结束')
                wait(lambda: attached()[claude_id]['title'] == 'Claude 已结束', 'Claude: final title update not saved')
                assert attached()[claude_id]['status'] == 'Finished'
            finally:
                if board:
                    post(board, 0x0010, 0, 0)
                try:
                    child.wait(timeout=2)
                except subprocess.TimeoutExpired:
                    child.terminate()
    print('Three-source smoke: Codex, DSH compressed v4, Claude Desktop Code, CLI/subagent filter, attachment, acknowledgement, rename, progress, approval and no-focus wake passed.')


if __name__=='__main__':
    exe = Path(sys.argv[1] if len(sys.argv)>1 else 'target/release/todo-board.exe').resolve(strict=True)
    verify_icon(exe)
    run(exe)
    run_projection(exe)
    run_dsh(exe)
