package io.github.takahirox.recompiler;

import android.content.Context;
import android.graphics.*;
import android.view.*;
import java.util.concurrent.atomic.AtomicInteger;

final class Controls extends View {
    static final int START=2048;
    static final int[] MASK={1024,256,512,64,32,16,8,128,START};
    static final String[] LABEL={"A","B","C","X","Y","Z","L","R","START"};
    final Paint paint=new Paint(Paint.ANTI_ALIAS_FLAG);
    final float[] x=new float[9], y=new float[9];
    final AtomicInteger pulse=new AtomicInteger();
    float dx,dy,r;
    volatile int touch,keys;
    boolean visible=true;

    Controls(Context ctx){
        super(ctx);
        paint.setTypeface(Typeface.create("sans-serif-medium",Typeface.NORMAL));
        paint.setTextAlign(Paint.Align.CENTER);
    }
    @Override protected void onSizeChanged(int w,int h,int oldW,int oldH){
        r=Math.min(w/16.8f,h/10.8f);
        float mid=h-r*3.3f;
        dx=3.6f*r;
        dy=mid;
        for(int i=0;i<6;i++){
            x[i]=w-r*(6.1f-2.12f*(i%3));
            y[i]=mid+r*(i<3?1.25f:-0.88f)-r*(i%3)*0.22f;
        }
        x[6]=dx;x[7]=w-dx;x[8]=w/2f;
        y[6]=y[7]=mid-3.8f*r;
        y[8]=h-1.45f*r;
    }
    void button(Canvas c,float x,float y,float radius,int mask,String text){
        boolean down=((touch|keys)&mask)!=0;
        paint.setStyle(Paint.Style.FILL);
        paint.setColor(down?0xff71f1cb:0xaa1e2c3e);
        c.drawCircle(x,y,radius,paint);
        paint.setColor(down?0xff08121f:0xffc8d7e5);
        paint.setStrokeWidth(r*0.035f);
        paint.setStyle(Paint.Style.STROKE);
        c.drawCircle(x,y,radius,paint);
        paint.setStyle(Paint.Style.FILL);
        paint.setTextSize(radius*(mask==START?0.45f:0.82f));
        c.drawText(text,x,y-(paint.ascent()+paint.descent())/2,paint);
    }
    @Override protected void onDraw(Canvas c){
        if(!visible)return;
        button(c,dx-r*1.5f,dy,r,16384,"◀");button(c,dx+r*1.5f,dy,r,32768,"▶");
        button(c,dx,dy-r*1.5f,r,4096,"▲");button(c,dx,dy+r*1.5f,r,8192,"▼");
        for(int i=0;i<9;i++)button(c,x[i],y[i],r*(i<3||i==8?1:0.83f),MASK[i],LABEL[i]);
    }
    @Override public boolean onTouchEvent(MotionEvent e){
        if(!visible)return false;
        int bits=0;
        int action=e.getActionMasked();
        if(action!=MotionEvent.ACTION_CANCEL&&action!=MotionEvent.ACTION_UP)
            for(int i=0;i<e.getPointerCount();i++){
                if(action==MotionEvent.ACTION_POINTER_UP&&i==e.getActionIndex())continue;
                float a=e.getX(i),b=e.getY(i),u=a-dx,v=b-dy;
                if(u*u+v*v<r*r*7.6f){
                    if(Math.abs(u)>0.48f*r)bits|=u<0?16384:32768;
                    if(Math.abs(v)>0.48f*r)bits|=v<0?4096:8192;
                }else for(int j=0;j<9;j++){
                    u=a-x[j];v=b-y[j];
                    if(u*u+v*v<r*r*1.12f){bits|=MASK[j];break;}
                }
            }
        pulse.getAndAccumulate(bits&~touch,(a,b)->a|b);
        touch=bits;
        invalidate();return true;
    }
    boolean key(KeyEvent e){
        int bit;
        switch(e.getKeyCode()){
            case KeyEvent.KEYCODE_DPAD_UP:bit=4096;break;
            case KeyEvent.KEYCODE_DPAD_DOWN:bit=8192;break;
            case KeyEvent.KEYCODE_DPAD_LEFT:bit=16384;break;
            case KeyEvent.KEYCODE_DPAD_RIGHT:bit=32768;break;
            case KeyEvent.KEYCODE_ENTER:case KeyEvent.KEYCODE_BUTTON_START:bit=START;break;
            case KeyEvent.KEYCODE_Z:case KeyEvent.KEYCODE_BUTTON_A:bit=1024;break;
            case KeyEvent.KEYCODE_X:case KeyEvent.KEYCODE_BUTTON_B:bit=256;break;
            case KeyEvent.KEYCODE_C:case KeyEvent.KEYCODE_BUTTON_C:bit=512;break;
            case KeyEvent.KEYCODE_A:case KeyEvent.KEYCODE_BUTTON_X:bit=64;break;
            case KeyEvent.KEYCODE_S:case KeyEvent.KEYCODE_BUTTON_Y:bit=32;break;
            case KeyEvent.KEYCODE_D:case KeyEvent.KEYCODE_BUTTON_Z:bit=16;break;
            case KeyEvent.KEYCODE_Q:case KeyEvent.KEYCODE_BUTTON_L1:bit=8;break;
            case KeyEvent.KEYCODE_W:case KeyEvent.KEYCODE_BUTTON_R1:bit=128;break;
            default:return false;
        }
        if(e.getAction()==KeyEvent.ACTION_DOWN){
            if((keys&bit)==0)pulse.getAndAccumulate(bit,(a,b)->a|b);
            keys|=bit;
        }else keys&=~bit;
        invalidate();return true;
    }
    int held;
    int sample(){
        int tapped=pulse.getAndSet(0),result=touch|keys|tapped|held;
        held=tapped&START;
        return result;
    }
    void reset(){keys=touch=held=0;pulse.set(0);invalidate();}
}
