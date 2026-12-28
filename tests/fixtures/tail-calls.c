/* Tail calls: every shape, called deeply enough to overflow without them. */
#include <stdio.h>
#include <stdarg.h>
struct p{long a,b;}; struct h{double a,b,c,d;}; struct big{long a[5];}; struct m{long a;double b;};
#define NI __attribute__((noinline))
NI long count(long n,long acc);
NI long count2(long n,long acc){ if(!n) return acc; return count(n-1,acc+1);}
NI long count(long n,long acc){ if(!n) return acc; return count2(n-1,acc+2);}
NI struct p pp(long n,struct p v); NI struct p pq(long n,struct p v){ if(!n) return v; v.a+=n; return pp(n-1,v);}
NI struct p pp(long n,struct p v){ if(!n) return v; v.b^=n; return pq(n-1,v);}
NI struct m mm(long n,struct m v); NI struct m mq(long n,struct m v){ if(!n) return v; v.a+=n; return mm(n-1,v);}
NI struct m mm(long n,struct m v){ if(!n) return v; v.b+=n; return mq(n-1,v);}
NI double dd(int n,double x); NI double de(int n,double x){ return n?dd(n-1,x*0.5+1):x;} NI double dd(int n,double x){ return n?de(n-1,x+n):x;}
typedef int(*fn)(int,int,int,int,int,void*);
NI int f1(int a,int b,int c,int d,int e,void*g){ return a?((fn)g)(a-1,c,b,e,d+1,g):b+c*2+d*3+e*5;}
static int cnt; NI void v1(int n); NI void v2(int n){ if(n){cnt++; v1(n-1);} } NI void v1(int n){ if(n){cnt+=2; v2(n-1);} else cnt=-cnt; }
NI int esc(int*p,int n){ return *p+n; }
NI int local(int n){ int x=n*3; return esc(&x,n); }
NI int arr(int n){ int x[4]; for(int i=0;i<4;i++)x[i]=n+i; return esc(x+2,n); }
NI int bylit(int n){ return esc((int[]){n,2,3},n); }
NI int sum(int n,...){ va_list a; va_start(a,n); int s=0; while(n--) s+=va_arg(a,int); va_end(a); return s; }
NI int cv(int a,int b,int c){ return sum(3,a,b,c); }
NI signed char nc(int x){ return x; } NI int widen(int x){ return nc(x); } NI signed char same(int x){ return nc(x+1); } NI unsigned char uc(int x){ return nc(x); }
NI long lg(long x){ return x*0x100000001L; } NI int trunc_(long x){ return lg(x); } NI long wid(long x){ return (int)lg(x); } NI unsigned long uw(long x){ return (unsigned)trunc_(x);}
NI struct big bb(int x){ struct big b={{x,x+1,x+2,x+3,x+4}}; return b; } NI struct big bc(int x){ return bb(x+1); }
NI long bs(struct big b,int k){ return b.a[0]+b.a[4]*k; } NI long bt(int k){ return bs(bb(k),k); } NI long bu(struct big b,int k){ return bs(b,k+1); }
NI int nine(int a,int b,int c,int d,int e,int f,int g,int h,int i,int j){ return a+2*b+3*c+4*d+5*e+6*f+7*g+8*h+9*i+10*j; }
NI int ten(int a,int b,int c,int d,int e,int f,int g,int h,int i,int j){ return nine(j,i,h,g,f,e,d,c,b,a); }
NI float ff(float x){ return x*2; } NI double fd(float x){ return ff(x); } NI float df(double x){ return dd(0,x); }
NI struct p swap(struct p v){ struct p q={v.b,v.a}; return q; } NI struct p viaswap(struct p v){ struct p r=swap(v); struct p s={r.b,r.a}; return s; }
NI struct p keep(struct p v){ struct p r=swap(v); return r; } NI __int128 w(long a,long b){ return (__int128)a*b; } NI __int128 ww(long a){ return w(a,a+1); }
NI int saved(int a,int b,fn g){ int x=lg(a),y=lg(b),z=lg(a^b); cnt+=x; return g(0,x,y,z,a,0); }
NI int vla(int n){ int x[n]; for(int i=0;i<n;i++)x[i]=i; return esc(x+n-1,n); }
NI _Bool tb(int x){ return x>3; } NI _Bool tb2(int x){ return tb(x+1); } NI int tb3(int x){ return tb(x); }
NI struct h hh(int x){ struct h h={x,x+1,x+2,x+3}; return h; } NI struct h hi(int x){ return hh(x*2); }
int main(void){ long N=10000000;
 printf("%ld\n",count(N,0)); struct p v={1,2}; v=pp(N,v); printf("%ld %ld\n",v.a,v.b); struct m q={1,.5}; q=mm(N,q); printf("%ld %g\n",q.a,q.b);
 printf("%g %d\n",dd(N,1),f1(N,1,2,3,4,f1)); v1(N); printf("%d\n",cnt); printf("%d %d %d %d\n",local(7),arr(8),bylit(9),vla(10));
 printf("%d %d %d %d %d\n",cv(1,2,3),widen(200),same(127),uc(-1),widen(-1)); printf("%d %ld %lu\n",trunc_(-5),wid(-6),uw(-7));
 struct big b=bc(4); printf("%ld %ld %ld\n",b.a[4],bt(6),bu(b,2)); printf("%d\n",ten(1,2,3,4,5,6,7,8,9,10)); printf("%g %g\n",fd(1.5),df(2.25));
 v=viaswap((struct p){3,4}); printf("%ld %ld\n",v.a,v.b); v=keep((struct p){3,4}); printf("%ld %ld\n",v.a,v.b); __int128 z=ww(1L<<62); printf("%lx %lx\n",(long)(z>>64),(long)z);
 printf("%d\n",saved(5,6,f1)); printf("%d %d %d\n",tb2(3),tb3(3),tb2(2)); struct h x=hi(4); printf("%g %g\n",x.a,x.d); }
