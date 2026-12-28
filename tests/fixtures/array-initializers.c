#include <stdio.h>
#include <string.h>
#include <wchar.h>
typedef struct{int a,b;}P; typedef struct{int n;char s[];}F; typedef struct{int n;P p[];}G; typedef struct{int a[2];int b;}Q; typedef union{int i;char c[8];}U; typedef struct{struct{int x;int y;};union{int u;float f;};char t[3];}A;
F f1={1,"abc"}; char g1[4]="wxyz"; G g={2,{{1,2},{3},{}}}; char g2[4]="wxyz"; G gd={1,{[2].b=5,{7,8}}}; static F f2={2,{'q','r'}}; static F f3={3,.s="hello"};
Q q1[]={1,2,3,4,5,6,7}; Q q2[]={{1,2,3},{{4},5}}; Q q3[]={{{1,2},3},4,5,6}; P p1[]={[2]={1,2},3,4}; P p2[]={1,2,[4].b=3,9}; int m[][2]={1,2,3,4,5}; int m2[][2]={{1},{2,3},4,5}; char st[][4]={"ab","cde",{'x'},{"q"}}; U us[]={1,2,{.c="abc"},{3}}; A as[]={1,2,3,"ab",{4,5,6,"c"},{.y=1,.f=2.5f,.t="z"}};
wchar_t w[]=L"héy"; wchar_t w2[6]=L"ab"; wchar_t w3[]={L"xyz"}; unsigned short u16[]=u"hi"; int e[]={[3]=1,[1]=2}; char *names[]={[1]="one","two",[0]="zero"}; struct{int a:3,b:5;unsigned c:9;}bf[]={1,-2,300,{.c=7,.a=-1}};
static int fn(void){return 7;} typedef struct{const char*n;int(*f)(void);int k[3];}T; T tb[]={{"a",fn,{1,2,3}},{"b",0,{[1]=5}},{.f=fn}};
#define S(x) printf(#x " %zu %zu\n",sizeof x,sizeof x/sizeof x[0])
static void d(const void*p,int n){const unsigned char*c=p;while(n--)printf("%d ",*c++);puts("");}
int main(int c,char**v){ S(q1);S(q2);S(q3);S(p1);S(p2);S(m);S(m2);S(st);S(us);S(as);S(w);S(w3);S(u16);S(e);S(names);S(bf);S(tb);
 d(q1,sizeof q1);d(q2,sizeof q2);d(q3,sizeof q3);d(p1,sizeof p1);d(p2,sizeof p2);d(m,sizeof m);d(m2,sizeof m2);d(st,sizeof st);d(as,sizeof as);d(w,sizeof w);d(w2,sizeof w2);d(w3,sizeof w3);d(u16,sizeof u16);d(e,sizeof e);d(&us[2],3);
 printf("%s %s %d %d %d %d %s %.2s %s %s %s\n",f1.s,f3.s,g.p[0].b,g.p[1].a,gd.p[2].b,gd.p[3].b,g1[0]=='w'?"ok":"no",f2.s,names[0],names[1],names[2]);
 for(int i=0;i<2;i++)printf("%d %d %u;",bf[i].a,bf[i].b,bf[i].c); printf("%d %d %d\n",tb[0].f(),tb[1].k[1],tb[2].f());
 Q l1[]={c,2,3,4,5,6,7}; Q l3[]={{{1,c},3},4,5,6}; P l4[]={[2]={c,2},3,4}; char ls[][4]={"ab","cde",{'x'},{"q"}}; A la[]={c,2,3,"ab",{4,5,6,"c"},{.y=1,.f=2.5f,.t="z"}}; wchar_t lw[6]=L"ab"; char big[40]="a somewhat longer string"; int rg[8]={[1 ... 5]=c+1,9}; S(l1);S(l3);S(l4);S(ls);S(la); d(l1,sizeof l1);d(l3,sizeof l3);d(l4,sizeof l4);d(ls,sizeof ls);d(la,sizeof la);d(lw,sizeof lw);d(big,40);d(rg,32); return 0; }
