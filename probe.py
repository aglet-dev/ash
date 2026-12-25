import os, signal, socket, sys, time
start = time.time()
name = socket.getfqdn("127.0.0.1")
took = time.time() - start
ignored = [s.name for s in signal.Signals if signal.getsignal(s) == signal.SIG_IGN]
blocked = [s.name for s in signal.pthread_sigmask(signal.SIG_BLOCK, [])]
fds = sorted(int(n) for n in os.listdir("/dev/fd"))
print(f"{sys.argv[1]}: getfqdn {took:.2f}s {name} ignored={ignored} blocked={blocked} fds={fds} "
      f"sid={os.getsid(0)} pgid={os.getpgid(0)} pid={os.getpid()} ppid={os.getppid()}", flush=True)
