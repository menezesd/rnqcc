#include <stdio.h>
#include <string.h>
#include <stdarg.h>
#include <stddef.h>
typedef char C32 __attribute__((aligned(32)));typedef struct{int a;long b[3];}S;typedef struct{char c;int v __attribute__((aligned(64)));}T;
#define M(p,n) ((int)((unsigned long)(p)%(n)))
__attribute__((noinline)) void use(void*p,void*q,void*r){printf("%d %d %d\n",M(p,32),M(q,64),M(r,32));}
__attribute__((noinline)) int f(int n){_Alignas(32) char w=n;_Alignas(64) int a[3]={n,2};C32 c='x';use(&w,a,&c);printf("%d %d %d %d %c %zu %zu\n",w,a[0],a[1],a[2],c,sizeof a,sizeof w);return a[0]+w;}
__attribute__((noinline)) int g(int n){_Alignas(128) S s={n,{1,[2]=n+1}},*p=&s;T t={'q',n};T u=t;_Alignas(64) char str[]="hello there";_Alignas(64) wchar_t ws[4]=L"ab";
 s.b[1]+=5;p->a++;int k=s.b[2]+s.b[1]+s.a;_Alignas(32) long at=3;__atomic_fetch_add(&at,n,5);int e=__sync_val_compare_and_swap(&at,at,9);
#ifdef __aarch64__
 asm("add %0, %0, #1":"+r"(at));
#else
 asm("incq %0":"+m"(at));
#endif
 printf("%d %d %d %d %d %s %d %ld %d\n",M(&s,128),M(&t,64),M(&u,64),M(str,64),M(ws,64),str,(int)ws[1],at,e);printf("%d %d %d\n",k,u.v,t.c);
 for(_Alignas(64) int i[2]={0,3};i[0]<i[1];i[0]++){if(i[0]==1)continue;printf("i%d %d ",i[0],M(i,64));}
 switch(n){_Alignas(64) int z[4];case 1:z[0]=4;printf("z%d %d\n",z[0],M(z,64));break;default:z[1]=5;printf("Z%d %d\n",z[1],M(z,64));}
 int j=0;again:;_Alignas(64) int q[2]={j,j+1};if(++j<3)goto again;printf("%d %d %d\n",q[0],q[1],M(q,64));return n?g(n-1)+M(&s,128):0;}
int va(int n,...){_Alignas(64) va_list ap;va_start(ap,n);int t=0;while(n--)t+=va_arg(ap,int);va_end(ap);return t;}
int main(int c,char**v){f(c);f(c+4);printf("%d\n",g(2));printf("%d\n",va(3,4,5,6));struct{T t;int y;}o={{1,2},3};printf("%d %d %d\n",M(&o,64),o.t.v,o.y);return 0;}
