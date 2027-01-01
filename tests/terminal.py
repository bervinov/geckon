# Group comfort: a terminal window for geckon debug.
"""terminal.py geckon container: the shell of geckon debug in a real terminal. Prints the window size before and after a
change, the answer of the terminal where the cursor is, the code of a command stopped by Ctrl+C, its own exit code."""
import fcntl, os, pty, re, select, signal, struct, sys, termios, time


def size(terminal, rows, columns):
    fcntl.ioctl(terminal, termios.TIOCSWINSZ, struct.pack('HHHH', rows, columns, 0, 0))


shell, screen = pty.fork()
if not shell:
    size(0, 24, 80)  # here, not from outside: otherwise on a busy Mac the program could read a zero size first
    os.environ['TERM'] = 'xterm-256color'
    os.execv(sys.argv[1], [sys.argv[1], 'debug', sys.argv[2]])
text = ''
ASKED, ANSWER = '\x1b[6n', b'\x1b[24;9R'  # so ash asks after the prompt where the cursor is, so the terminal answers


def hear(what):
    """Reads the screen until what we are waiting for appears."""
    global text
    end = time.time() + 15
    while time.time() < end:
        found = re.search(what, text)
        if found:
            text = text[found.end():]
            return found
        if select.select([screen], [], [], .1)[0]:
            try:
                before = text.count(ASKED)
                text += os.read(screen, 65536).decode(errors='replace')
                os.write(screen, ANSWER * (text.count(ASKED) - before))
            except OSError:
                break
    sys.exit(f'did not get {what!r}: {text!r}')


def prompt():
    hear(r'# (\x1b\[6n)?$')


def type_in(line):
    os.write(screen, line.encode())


prompt()
type_in('stty size\r')
before = hear(r'\n(\d+ \d+)\r')[1]
prompt()
size(screen, 50, 132)
time.sleep(.3)
type_in('stty size\r')
after = hear(r'\n(\d+ \d+)\r')[1]
prompt()
type_in("printf '\\033[6n'; read -rsn 7 where; echo \"${where#?}\"\r")
cursor = hear(r'(\[\d+;\d+R)\r')[1]
prompt()
type_in('sleep 100\r')
hear('sleep 100\r')
time.sleep(.3)
type_in('\x03')
prompt()
type_in('echo $?\r')
stopped = hear(r'\n(\d+)\r')[1]
prompt()
type_in('exit 5\r')
signal.alarm(15)
try:
    while os.read(screen, 65536):  # macOS does not let a program end until its output is read
        pass
except OSError:
    pass
print(before, after, cursor, stopped, os.waitstatus_to_exitcode(os.waitpid(shell, 0)[1]), sep=', ')
