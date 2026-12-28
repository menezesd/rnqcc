#include <stdio.h>
#include <stddef.h>
typedef int I16 __attribute__((aligned(16)));typedef int I2 __attribute__((aligned(2)));typedef struct{int x;}S16 __attribute__((aligned(16)));typedef struct{char c;}__attribute__((aligned(8))) T8;
typedef I16 *P16;typedef I16 A3;typedef S16 *PS,S17;typedef long L4 __attribute__((aligned(4)));typedef int V __attribute__((vector_size(16),aligned(1)));typedef int (*F16)(I16);typedef unsigned long long __attribute__((aligned(8))) u8a;
struct a{char c;I16 v;char d;};struct b{char c;I2 v;};struct c{char c;S16 v;};struct d{char c;P16 p;I16*q;PS r;S17 s;};struct e{char c;L4 l;};struct f{char c;V v;};struct g{char c;I16 b:3;};struct h{char c;A3 a;F16 f;const I16 k;};struct i{char c;T8 t[2];};struct j{struct{char q;void(*f)(I16);}m;int z;};union k{char c;I16 v;};struct l{char c;u8a x;};struct m{char c;I2 v __attribute__((aligned(8)));};struct n{I16 a;int b;}__attribute__((packed));
#define Q(t) printf(#t " %zu %zu\n",sizeof(struct t),_Alignof(struct t));
struct o{int a;V v;char e;};static struct o go={1,{2,3,4,5},6};
int main(void){Q(a)Q(b)Q(c)Q(d)Q(e)Q(f)Q(g)Q(h)Q(i)Q(j)Q(l)Q(m)Q(n)Q(o) printf("%zu %zu\n",sizeof(union k),_Alignof(union k));
printf("%zu %zu %zu %zu %zu %zu %zu %zu\n",_Alignof(I16),_Alignof(I16*),_Alignof(P16),_Alignof(I2),_Alignof(S16),_Alignof(PS),_Alignof(V),_Alignof(T8));
printf("%zu %zu %zu %zu\n",offsetof(struct d,p),offsetof(struct d,q),offsetof(struct d,s),offsetof(struct h,k));
{typedef char C32 __attribute__((aligned(32)));struct z{char a;C32 b;};_Alignas(C32) char w;printf("%zu %d\n",sizeof(struct z),(int)((size_t)&w%32));}
struct o lo={7,{8,9,10,11},12};lo.v+=go.v;printf("%d %d %d %d %d %d\n",lo.a,lo.v[0],lo.v[1],lo.v[2],lo.v[3],lo.e);return 0;}
