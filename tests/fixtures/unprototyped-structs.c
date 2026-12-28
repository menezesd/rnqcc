#include <stdio.h>
struct h{double a,b;}; struct s{int a;long b;}; struct f{float x,y,z;}; struct big{long a[4];};
void foo(int k,struct h x){printf("%d %g %g\n",k,x.a,x.b);}
void bar(struct s x,double d){printf("%d %ld %g\n",x.a,x.b,d);}
void baz(struct f x,int k){printf("%g %g %g %d\n",x.x,x.y,x.z,k);}
void bg(struct big b,int k){printf("%ld %ld %d\n",b.a[0],b.a[3],k);}
void cx(__complex__ float c,int k){printf("%g %g %d\n",__real__ c,__imag__ c,k);}
int main(){struct h h={1,2};struct s s={3,4};struct f f={5,6,7};struct big b={{8,9,10,11}};__complex__ float c=1+2i;
 void (*p)()=(void(*)())foo;p(1,h);p=(void(*)())bar;p(s,2.5);p=(void(*)())baz;p(f,1);p=(void(*)())bg;p(b,3);p=(void(*)())cx;p(c,4);}
