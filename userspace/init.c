/* Minimal AArch64 Linux userspace, using the syscall ABI without libc. */
static long call(long n,long a,long b,long c,long d) {
 register long x8 __asm__("x8")=n;
 register long x0 __asm__("x0")=a;
 register long x1 __asm__("x1")=b;
 register long x2 __asm__("x2")=c;
 register long x3 __asm__("x3")=d;
 __asm__ volatile("svc 0":"+r"(x0):"r"(x8),"r"(x1),"r"(x2),"r"(x3):"memory");return x0;
}
static void puts(const char *s){long n=0;while(s[n])n++;call(64,1,(long)s,n,0);}
static int eq(const char*a,const char*b){while(*a && *a==*b){a++;b++;}return *a==*b;}
static void cat(const char*p){char b[1024];long f=call(56,-100,(long)p,0,0),n;if(f<0){puts("open failed\n");return;}while((n=call(63,f,(long)b,sizeof b,0))>0)call(64,1,(long)b,n,0);call(57,f,0,0,0);}
void _start(void){
 call(40,(long)"proc",(long)"/proc",(long)"proc",0);
 puts("\nHATOS QEMU READY\nMinimal init: help, uname, cpuinfo, meminfo, reboot\n");
 for(;;){char b[80];long n=0;puts("hatos> ");while(n<79){char c;long r=call(63,0,(long)&c,1,0);if(r<=0)continue;if(c=='\n'||c=='\r')break;b[n++]=c;}b[n]=0;
 if(eq(b,"help"))puts("help uname cpuinfo meminfo reboot\n");
 else if(eq(b,"uname"))cat("/proc/version");
 else if(eq(b,"cpuinfo"))cat("/proc/cpuinfo");
 else if(eq(b,"meminfo"))cat("/proc/meminfo");
 else if(eq(b,"reboot"))call(142,0xfee1dead,672274793,0x1234567,0);
 else if(n)puts("Unknown command; try help\n");
 }
}
